import {
  type CodeResponse, type DeleteOp, type DeviceInfo, type FileRef, type GroupRow, type HistoryResponse, type ItemRow, LIMITS,
  type MeResponse,
  type Op, type Person, type PutOp, type RecoverGroup, type RecoverItem, type RecoverRequest, type RecoverResponse, type RegisterRequest, type RegisterResponse, type Scope, type SyncResponse,
  type TrashResponse, type UsageResponse, type VersionRow, byteLength, encodeData, isFileId, isGroupId, isItemId, isScope, isService, ownerOf,
} from '../shared/protocol.ts';
import { ChangedError, CloudError, type CloudErrorCode, NotSavedError } from './errors.ts';
import { FileRoom, type FileView, type OpenOptions, filesInUse, onlyHere, unlinked } from './files.ts';
import { IdbStore } from './idb.ts';
import {
  type Held, type MetaValue, MemoryStore, type Pending, type Store, type StoredFile, type StoredGroup, type StoredItem,
  TABLES, type Tx, fileKey, itemKey,
} from './store.ts';
import { type FileTransport, type Reply, type Transport, httpFiles, httpTransport } from './transport.ts';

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
  /** いま見えている版。書き直すたびに変わる。まだ送れていない変更なら、その書き込みの版で、サーバーに入っても変わらない */
  ver: string;
  service: string;
  owner: string;
  scope: Scope;
  /** 書いた時刻 */
  updatedAt: number;
  /** まだ送れていない変更がある */
  pending: boolean;
  /** 使っているファイル。なければ、ない */
  files?: ItemFile[];
}
/**
 * 件があるか。消した印を見たときだけ removed になる。pending は、この端末で消し、まだ送れていない。
 * unknown は、消えたのか、見えないだけなのかが分からない。why は、
 * hidden: まとまりが見えない、receiving: まだ受け取り終えていない、missing: 受け取り終えたが、件も、消した印もない
 */
export type Presence =
  | { state: 'here'; item: ItemView }
  | { state: 'removed'; pending: boolean }
  | { state: 'unknown'; why: 'hidden' | 'receiving' | 'missing' };
export interface ItemFile {
  id: string;
  /** まだ送っていないファイルが端末にもなければ、分からない */
  size: number | null;
  /** 中身がサーバーにない。中身を持つ端末がつながれば戻る。だれも持っていなければ、戻らない */
  missing: boolean;
}
export type SyncOutcome = 'ok' | 'offline' | 'unregistered' | 'error';

export interface Writer {
  createGroup(service: string, scope: Scope): string;
  /** files は、この版が使うファイル（addFile の返り値）を全部。書き直すときも、使い続けるものは毎回渡す。書いた版を返す */
  put(group: string, id: string, data: unknown, files?: readonly string[]): string;
  remove(group: string, id: string): void;
  /**
   * 画面にある版が seen（ItemView の ver）のままなら書く。null なら、件がないときだけ書く。
   * 1つでも違えば、write で頼んだものは1つも書かず、ChangedError を投げる。
   * 比べるのは、この端末に届いている版。まだ届いていない版があれば、put や remove と同じ決まりになる
   */
  putIf(group: string, id: string, data: unknown, seen: string | null, files?: readonly string[]): string;
  /** 画面にある版が seen のままなら消す */
  removeIf(group: string, id: string, seen: string): void;
  /**
   * removeIf と同じで、変更の番号を uid にする。届くと、消した印の ver がこの番号になる。
   * 番号は毎回新しく作る。形が違うか、送信待ちにあれば、write が invalid で断る
   */
  removeIfAs(group: string, id: string, seen: string, uid: string): void;
  /** 共有を切り替える。持ち主だけができる */
  share(group: string, scope: Scope): void;
}

interface Me {
  key: string;
  device: string;
  person: string;
  /** 作り直したサーバーに、本人だと示すのに使う */
  secret: string;
  /** 登録したサーバーの目印 */
  server: string;
  /** 前に登録していたサーバー。作り直したサーバーと1回も同期しないまま登録し直しても、残っているデータの元が分かるように */
  past?: string[];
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
  files?: FileTransport;
  partBytes?: number;
  now?: () => number;
  newId?: () => string;
}

/** uid は、先に決めた版の ID。seen は、画面にあるはずの版（null なら、ないはず） */
type Change =
  | { kind: 'group'; group: string; service: string }
  | { kind: 'put'; group: string; id: string; data: unknown; approved?: Scope; files?: readonly string[]; uid?: string; seen?: string | null }
  | { kind: 'delete'; group: string; id: string; uid?: string; seen?: string }
  | { kind: 'share'; group: string; scope: Scope };

/** crypto.randomUUID は http のページでは使えないので、自分で作る */
export function newId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

function localKeys(name: string): KeyStore {
  return {
    load: () => JSON.parse(localStorage.getItem(name) ?? 'null') as Me | null,
    save: (me) => (me ? localStorage.setItem(name, JSON.stringify(me)) : localStorage.removeItem(name)),
  };
}

const toOp = ({ op, shown }: Pending): Op => (op.kind === 'share' ? { ...op, shown: (shown ?? []).map(([, ver]) => ver) } : op);

const outcomeOf = (e: unknown): SyncOutcome =>
  e instanceof CloudError && (e.code === 'offline' || e.code === 'unregistered') ? e.code : 'error';

/**
 * いま送れる変更。ファイルを送り終えていない件は後にし、ほかの件は先に送る。
 * 同じ件の変更の順番は変えない。「家族にする」は、そのまとまりの変更が全部出てから送る
 */
async function sendable(tx: Tx, outbox: Pending[]): Promise<Pending[]> {
  const unsent = new Set((await tx.all('files')).filter((f) => (f.state === 'unsent' && !f.denied) || f.state === 'adding').map((f) => f.k));
  if (unsent.size === 0) return outbox;
  const waiting = new Set<string>();
  return outbox.filter(({ op }) => {
    if (op.kind === 'share') return op.scope === 'private' || !waiting.has(op.group);
    if (op.kind === 'group') return true;
    const k = itemKey(op.group, op.id);
    if (!waiting.has(k) && !(op.kind === 'put' && op.files?.some((id) => unsent.has(fileKey(op.group, id))))) return true;
    waiting.add(k).add(op.group);
    return false;
  });
}

/** 画面にある版。last は、その件の送信待ちの最後の変更。見えていなければ null */
function currentVer(last: Pending | undefined, stored: StoredItem | undefined): string | null {
  if (last) return last.op.kind === 'put' ? last.op.uid : null;
  return stored && !stored.deleted ? stored.ver : null;
}

const about = ({ group, service, owner, scope }: GroupView) => ({ group, service, owner, scope });
function storedView(g: GroupView, i: StoredItem): ItemView {
  const files = i.files?.map(({ id, size, missing }): ItemFile => ({ id, size, missing }));
  return { ...about(g), id: i.id, data: i.data, ver: i.ver, updatedAt: i.stamp, pending: false, ...(files && { files }) };
}
/** before は、その前に見えていた版のファイル */
async function pendingView(tx: Tx, g: GroupView, op: PutOp, before: ItemFile[] | undefined): Promise<ItemView> {
  const files: ItemFile[] = [];
  for (const id of op.files ?? []) {
    const size = (await tx.get('files', fileKey(op.group, id)))?.size;
    files.push(size !== undefined ? { id, size, missing: false } : (before?.find((f) => f.id === id) ?? { id, size: null, missing: false }));
  }
  return { ...about(g), id: op.id, data: op.data, ver: op.uid, updatedAt: op.at, pending: true, ...(files.length > 0 && { files }) };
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
  readonly #files: FileRoom;
  readonly #now: () => number;
  readonly #newId: () => string;
  readonly #online: boolean;
  readonly #mergeMs: number;
  readonly #channel: BroadcastChannel | null;
  /** 端末にデータを残さない動きでは、画面の中身はタブごとに違う */
  readonly #tab: string | null;
  #me: Me | null = null;
  #rebuilt = false;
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
    this.#files = new FileRoom({
      store, transport: o.files ?? httpFiles(o.url ?? ''), partBytes: o.partBytes ?? LIMITS.partBytes,
      now: this.#now, newId: this.#newId, key: () => this.#me?.key ?? null,
      call: (path, body, key) => this.#call(path, body, key),
      writeAs: (key, fn) => this.#writeAs({ key }, fn),
      visible: async (tx, group) => (await this.#view(tx)).has(group),
      emit: () => this.#emit(),
    });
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
    await cloud.#files.tidy().catch(() => undefined);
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
  #writeAs<T>(me: Pick<Me, 'key'>, fn: (tx: Tx) => Promise<T>): Promise<T> {
    return this.#store.tx('readwrite', async (tx) => {
      if ((await this.#registered(tx))?.key !== me.key) throw new CloudError('unregistered');
      return fn(tx);
    });
  }
  async #wipe(tx: Tx): Promise<void> {
    for (const t of TABLES) for (const row of await tx.all(t)) tx.del(t, row.k);
    this.#dropped = true;
  }

  get person(): string | null {
    return this.#me?.person ?? null;
  }
  /**
   * サーバーが作り直されていて、この端末の登録がなくなっている。端末のデータは残っていて、登録し直すと、サーバーに戻る。
   * 同期の結果が unregistered のときに見る。false なら、この端末が外されたか、サーバーを登録より前の控えに戻した
   */
  get rebuilt(): boolean {
    return this.#rebuilt;
  }

  /**
   * 番号でこの端末を登録する。外されたあとや、サーバーが作り直されたあとに登録し直しても、端末に残っているデータはそのまま使う。
   */
  async register(code: string, deviceName: string): Promise<void> {
    const last = await this.#store.tx('readonly', (tx) => this.#registered(tx));
    const servers = last ? [last.server, ...(last.past ?? [])] : [];
    const body: RegisterRequest = { code, name: deviceName, person: last?.person ?? null, secret: last?.secret ?? null, servers };
    const reply = await this.#call('/v1/register', body, null);
    if (reply.status === 401) throw new CloudError('bad_code');
    if (reply.status === 429) throw new CloudError('try_later');
    if (reply.status === 409) throw new CloudError((reply.body as { error: 'no_person' | 'person_exists' | 'person_taken' | 'wrong_person' }).error);
    if (reply.status !== 200) throw new CloudError('server');
    const got = reply.body as RegisterResponse;
    const me: Me = { ...got, past: servers.filter((s) => s !== got.server).slice(0, LIMITS.servers - 1) };
    const bad = await this.#store.tx('readwrite', async (tx) => {
      const before = await this.#registered(tx);
      if (before && before.person !== me.person) return 'wrong_person';
      // 同じ ID でも、秘密が違えば、別の人が引き継いだもの。つなぐと、この端末の「自分だけ」が渡ってしまう
      if (before && before.secret !== me.secret) return 'person_taken';
      // 端末に残さない動きでは、別のタブが消したあとも、このタブの中に前の人のデータが残っている
      if (this.#keys && this.#me?.person !== me.person) await this.#wipe(tx);
      tx.put('meta', { k: 'me', v: me });
      this.#keys?.save(me);
      if (before && before.server !== me.server) await this.#moved(tx);
      return null;
    });
    if (bad) {
      await this.#call('/v1/devices/remove', { device: me.device }, me.key).catch(() => undefined);
      throw new CloudError(bad);
    }
    this.#me = me;
    this.#rebuilt = false;
    await this.#cleanUp();
    this.#emit();
  }

  /**
   * 別のサーバーに登録した。前のサーバーの番号を「ここまで見た」として送ると、作り直したあとに前のサーバーの控えが見つかって戻したとき、
   * 見ていない版まで見たことになり、消した件と一緒に消える。何を見たかは、版の名前だけで伝える
   */
  async #moved(tx: Tx): Promise<void> {
    for (const i of await tx.all('items')) tx.put('items', { ...i, foreign: true });
    for (const p of await tx.all('outbox')) if ('baseVer' in p.op) tx.put('outbox', { ...p, op: { ...p.op, base: 0 } });
  }

  /** この端末に残っているものを全部消す。送れていない変更と、送れなかった分も消える */
  async forget(): Promise<void> {
    await this.#store.tx('readwrite', async (tx) => {
      await this.#wipe(tx);
      this.#keys?.save(null);
    });
    this.#me = null;
    await this.#cleanUp();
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
        for (const i of await tx.itemsOf(g.group)) if (!i.deleted) live.set(i.id, storedView(g, i));
        for (const { op } of pending) {
          if (op.group !== g.group) continue;
          if (op.kind === 'put') live.set(op.id, await pendingView(tx, g, op, live.get(op.id)?.files));
          if (op.kind === 'delete') live.delete(op.id);
        }
        out.push(...live.values());
      }
      return out;
    });
  }

  /** 1つの件。ないときは、消されたのか、分からないのかを分けて返す。分からないものを、消えたとみなさないこと */
  async item(group: string, id: string): Promise<Presence> {
    return this.#store.tx('readonly', async (tx): Promise<Presence> => {
      const pending = await tx.all('outbox');
      const token = await meta<string | null>(tx, 'token', null);
      const whole = token !== null && token === (await meta<string | null>(tx, 'seen', null));
      const g = (await this.#view(tx, pending)).get(group);
      if (!g) return { state: 'unknown', why: whole && !(await tx.get('groups', group)) ? 'hidden' : 'receiving' };
      const stored = await tx.get('items', itemKey(group, id));
      const ops = pending.map((p) => p.op).filter((op): op is PutOp | DeleteOp => 'id' in op && op.group === group && op.id === id);
      let item = stored && !stored.deleted ? storedView(g, stored) : null;
      for (const op of ops) item = op.kind === 'put' ? await pendingView(tx, g, op, item?.files) : null;
      if (item) return { state: 'here', item };
      if (ops.length > 0 || stored) return { state: 'removed', pending: ops.length > 0 };
      return { state: 'unknown', why: whole ? 'missing' : 'receiving' };
    });
  }

  /**
   * まとまりの中の消した印を、件の ID、印の番号（ver）、消された版の番号（was）で、1つずつ渡す。
   * まだ送れていない削除も含む。was は、分からなければ null。
   *
   * true は、まとまりが見えていて、受け取りも終わっている。false なら、何も渡さないか、一部しか渡していないことがあるので、
   * ここに出なかったものを、消えていないとみなさないこと
   */
  async eachRemoved(group: string, each: (id: string, ver: string, was: string | null) => void): Promise<boolean> {
    const { whole, removed } = await this.#store.tx('readonly', async (tx) => {
      const removed: [id: string, ver: string, was: string | null][] = [];
      const pending = await tx.all('outbox');
      if (!(await this.#view(tx, pending)).has(group)) return { whole: false, removed };
      const token = await meta<string | null>(tx, 'token', null);
      const whole = token !== null && token === (await meta<string | null>(tx, 'seen', null));
      /** 件ごとの、最後の書き込みより後の、はじめの削除。続けて消した分は、サーバーでは何もしない */
      const ops = new Map<string, { wrote: boolean; first?: DeleteOp }>();
      for (const { op } of pending) {
        if (!('id' in op) || op.group !== group) continue;
        const o = ops.get(op.id) ?? { wrote: false };
        ops.set(op.id, o);
        if (op.kind === 'delete') o.first ??= op;
        else {
          o.wrote = true;
          delete o.first;
        }
      }
      for (const i of await tx.itemsOf(group)) if (i.deleted && !ops.has(i.id)) removed.push([i.id, i.ver, i.was]);
      for (const [id, { wrote, first }] of ops) {
        if (!first) continue;
        const stored = wrote ? undefined : await tx.get('items', itemKey(group, id));
        // もう印がある件を消しても、サーバーの印は変わらない
        if (stored?.deleted) removed.push([id, stored.ver, stored.was]);
        // 消した版が決まるのは、手元の版が、消すときに見ていた版のままのときだけ。
        // online の動きは、送れなかった書き込みを取り消すので、サーバーに入っていても手元に残らず、決められない
        else removed.push([id, first.uid, !this.#online && stored && stored.ver === first.baseVer ? stored.ver : null]);
      }
      return { whole, removed };
    });
    for (const r of removed) each(...r);
    return whole;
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
    const put = (group: string, id: string, data: unknown, files?: readonly string[], seen?: string | null): string => {
      const uid = this.#newId();
      changes.push({ kind: 'put', group, id, data, uid, ...(files && { files }), ...(seen !== undefined && { seen }) });
      return uid;
    };
    const out = fn({
      createGroup: (service, scope) => {
        const group = `${me.person}.${this.#newId()}`;
        changes.push({ kind: 'group', group, service });
        if (scope !== 'private') changes.push({ kind: 'share', group, scope });
        return group;
      },
      put,
      remove: (group, id) => void changes.push({ kind: 'delete', group, id }),
      // seen を省くと版の確認が外れるので、型を通さない呼び出しは断る
      putIf: (group, id, data, seen, files) => {
        if (seen === undefined) throw new CloudError('invalid');
        return put(group, id, data, files, seen);
      },
      removeIf: (group, id, seen) => {
        if (seen === undefined) throw new CloudError('invalid');
        changes.push({ kind: 'delete', group, id, seen });
      },
      removeIfAs: (group, id, seen, uid) => {
        if (seen === undefined || !isItemId(uid)) throw new CloudError('invalid');
        changes.push({ kind: 'delete', group, id, seen, uid });
      },
      share: (group, scope) => void changes.push({ kind: 'share', group, scope }),
    });
    await this.#commit(me, async () => changes);
    return out;
  }

  /**
   * make は、書くものを、書くのと同じトランザクションの中で作る。used は、この書き込みで用が済む「送れなかった分」のキー。
   * online の動きでは、サーバーが受け取ってから消す。先に消すと、失敗したときに中身がなくなる
   */
  async #commit(me: Me, make: (tx: Tx) => Promise<Change[]>, used?: string): Promise<void> {
    if (this.#online) {
      const first = await this.#store.tx('readonly', (tx) => meta<string | null>(tx, 'token', null));
      if (first === null) this.#assertSynced(await this.sync());
    }
    const { now, added } = await this.#store.tx('readwrite', async (tx) => {
      // 同じ人が別のタブで登録し直しただけなら、続けて書ける
      const now = await this.#registered(tx);
      if (now?.person !== me.person) throw new CloudError('unregistered');
      const changes = await make(tx);
      const old = used === undefined ? undefined : await tx.get('held', used);
      const added = await this.#enqueue(tx, changes);
      if (old && !this.#online) {
        tx.del('held', old.k);
        await this.#release(tx, old);
      }
      return { now, added };
    });
    this.#emit();
    await this.#cleanUp();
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
    /** まとめて、送らずに済んだ変更 */
    const replaced: Pending[] = [];
    const lastShare = (group: string) => outbox.findLast((p) => p.op.kind === 'share' && p.op.group === group);
    /** まだ送れていない「家族にする」に付ける、押した画面の版（件の ID → 版）。この書き込みで変わる分だけ */
    const shown = new Map<string, Map<string, string>>();
    /** 見ていた版と違った件 */
    const changed = new Map<string, { group: string; id: string }>();

    for (const c of changes) {
      if (!isGroupId(c.group)) throw new CloudError('invalid');
      if (c.kind === 'delete' && c.uid !== undefined && outbox.some((p) => p.op.uid === c.uid)) throw new CloudError('invalid');
      const common = { uid: ('uid' in c && c.uid) || this.#newId(), group: c.group, at };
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
      if (c.seen !== undefined && c.seen !== currentVer(last, stored)) {
        changed.set(itemKey(c.group, c.id), { group: c.group, id: c.id });
        continue;
      }
      // 送れていない変更の上に書くときは、その変更を書いたときに見ていた版を引き継ぐ
      const from = last && 'baseVer' in last.op ? last.op : { base: stored && !stored.foreign ? stored.rev : 0, baseVer: stored?.ver ?? null };
      const seen = { base: from.base, baseVer: from.baseVer };
      let op: Pending['op'];
      let since = at;
      if (c.kind === 'delete') {
        op = { ...common, kind: 'delete', id: c.id, ...seen };
      } else {
        const encoded = encodeData(c.data);
        if ('bad' in encoded) throw new CloudError(encoded.bad);
        const files = [...(c.files ?? [])];
        if (files.length > LIMITS.files || !files.every(isFileId) || new Set(files).size < files.length) throw new CloudError('invalid');
        // 一度見えなくなったまとまりが、また見えている。送り終えても端末に残す。また見えなくなれば、そのときに決め直す
        for (const id of files) {
          const f = await tx.get('files', fileKey(c.group, id));
          if (f?.gone) tx.put('files', { ...f, gone: false });
        }
        op = {
          ...common, kind: 'put', id: c.id, data: JSON.parse(encoded.json), scope: c.approved ?? g.scope, ...seen,
          ...(files.length > 0 && { files }),
        };
        // 続けて書いた分をまとめる。古いほうを抜いて後ろに足すので、間にある「自分だけ」への切り替えを追い越さない
        // 本人が選んで送り直した分や、履歴から戻した分はまとめない。前後の版も履歴に残す
        if (c.approved !== undefined) since = 0;
        else if (last && last.op.kind === 'put' && !last.tried && Math.abs(at - last.since) < this.#mergeMs) {
          since = last.since;
          remove(last);
          replaced.push(last);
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
    if (changed.size > 0) throw new ChangedError([...changed.values()]);
    // 「家族にする」は、いつもまとまりの変更の最後に送る。届いたときの画面にない中身を、家族に見せないため。
    // 一度送ろうとしたものも動かしてよい（先に届いていれば、uid で見分けて2回目は無視される）
    for (const [group, now] of shown) {
      const p = lastShare(group)!;
      // 押したあとに上限を超えたら、入らない分は付けない。サーバーが断るので、本人に伝わる
      p.shown = [...now].slice(0, LIMITS.shown);
      moveToEnd(p);
    }
    tx.put('meta', { k: 'n', v: n });
    for (const { op } of replaced) if (op.kind === 'put') await unlinked(tx, op.group, op.files, at);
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
      if (same && used !== undefined && left.length === 0 && held.length === 0) {
        const old = await tx.get('held', used);
        tx.del('held', used);
        if (old) await this.#release(tx, old);
      }
      return { left, held, same };
    });
    if (left.length > 0 || held.length > 0) this.#emit();
    if (!same) throw new CloudError('unregistered');
    if (held[0]) throw new CloudError(held[0].reason);
    if (added.some((p) => this.#stopped.has(p.op.uid))) throw new CloudError('stopped');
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
   * reason が scope_changed か no_file なら resendHeld、not_found なら saveHeldAsNew で救える。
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
    if (h.reason !== 'scope_changed' && h.reason !== 'no_file') throw new CloudError(h.reason);
    await this.#commitAs(h.group, h.id, h.data, scope, h.files, key);
  }
  /**
   * 新しい「自分だけ」のまとまりに入れ直す。新しいまとまりの ID を返す。
   * ファイルは1つのまとまりにしか属さないので、使っていれば、新しい ID で送り直す。中の ID はサービスにしか分からないので、
   * fix で data を書き直す。ids は、前の ID から新しい ID を引く表。この端末に中身がなくて持っていけないものは null
   */
  async saveHeldAsNew(key: string, fix?: (data: unknown, ids: ReadonlyMap<string, string | null>) => unknown): Promise<string> {
    const me = this.#me;
    if (!me) throw new CloudError('unregistered');
    const group = `${me.person}.${this.#newId()}`;
    // ファイルの記録と件を1つのトランザクションで書く。間に同期の返事が入ると、まだどこにもないまとまりのものに見える
    const make = async (tx: Tx): Promise<Change[]> => {
      const h = await tx.get('held', key);
      if (!h) throw new CloudError('not_found');
      if (h.files && !fix) throw new CloudError('invalid');
      const ids = new Map<string, string | null>();
      for (const id of h.files ?? []) {
        const f = await tx.get('files', fileKey(h.group, id));
        const fresh = f?.state === 'here' || f?.state === 'unsent' ? this.#newId() : null;
        ids.set(id, fresh);
        if (!f || fresh === null) continue;
        tx.put('files', {
          ...f, k: fileKey(group, fresh), group, id: fresh, state: 'unsent', added: true, at: this.#now(), sent: 0,
          resend: false, ask: false, denied: false, lost: null, gone: false, check: false, error: null,
        });
      }
      const data = fix ? fix(h.data, ids) : h.data;
      const files = [...ids.values()].filter((id) => id !== null);
      return [{ kind: 'group', group, service: h.service }, { kind: 'put', group, id: h.id, data, files }];
    };
    await this.#commit(me, make, key);
    return group;
  }
  async discardHeld(key: string): Promise<void> {
    await this.#store.tx('readwrite', async (tx) => {
      const h = await tx.get('held', key);
      tx.del('held', key);
      if (h) await this.#release(tx, h, true);
    });
    await this.#cleanUp();
    this.#emit();
  }
  /** 「送れなかった分」の用が済んだ。まとまりがもう見えないか、本人が捨てたのなら、それだけが使っていたファイルも消す */
  async #release(tx: Tx, h: Held, discarded = false): Promise<void> {
    if (!h.files) return;
    const visible = (await tx.get('groups', h.group)) !== undefined;
    const { all } = await filesInUse(tx);
    for (const id of h.files) {
      const f = await tx.get('files', fileKey(h.group, id));
      if (!f || f.gone || all.has(f.k)) continue;
      if (!visible || (discarded && f.state === 'unsent' && !f.resend)) this.#dropFile(tx, f);
    }
    if (!discarded) await unlinked(tx, h.group, h.files, this.#now());
  }
  async #getHeld(key: string): Promise<Held> {
    const h = await this.#store.tx('readonly', (tx) => tx.get('held', key));
    if (!h) throw new CloudError('not_found');
    return h;
  }
  async #commitAs(group: string, id: string, data: unknown, scope: Scope, files?: readonly string[], used?: string): Promise<void> {
    if (!this.#me) throw new CloudError('unregistered');
    await this.#commit(this.#me, async (tx) => {
      const g = (await this.#view(tx)).get(group);
      if (!g) throw new CloudError('not_found');
      if (g.scope !== scope) throw new CloudError('scope');
      return [{ kind: 'put', group, id, data, approved: scope, ...(files && { files }) }];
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
    await this.#commitAs(version.group, version.id, version.data, scope, version.files?.map((f) => f.id));
  }

  // ---- ファイル ----

  /**
   * ファイルを端末に置き、ID を返す。この ID を、件を書くとき（put の files）に渡すと、その件と一緒に送る。
   * オフラインでも足せて、つながったら続きから送る。中身は変えられない。直したら、新しいファイルとして足す
   */
  async addFile(group: string, blob: Blob): Promise<string> {
    const me = this.#me;
    if (!me) throw new CloudError('unregistered');
    if (!(await this.#store.tx('readonly', (tx) => this.#view(tx))).has(group)) throw new CloudError('not_found');
    return this.#files.add(me.key, group, blob);
  }
  /** 中身を開く。一度開くと端末に残り、オフラインでも開ける。中身がどこにもなければ no_file */
  async openFile(group: string, id: string, o: OpenOptions = {}): Promise<Blob> {
    const me = this.#me;
    if (!me) throw new CloudError('unregistered');
    const ref = await this.#store.tx('readonly', async (tx): Promise<FileRef | undefined> => {
      const f = await tx.get('files', fileKey(group, id));
      // まだ送っていない自分のものは、まとまりが見えなくなっても開ける。別のまとまりに足し直せるように
      if (!(await this.#view(tx)).has(group) && !(f?.state === 'unsent' && onlyHere(f))) return undefined;
      if (f && !f.gone && (f.state === 'here' || f.state === 'unsent')) return { id, size: f.size, hash: f.hash ?? '', missing: false };
      return o.ref ?? (await tx.itemsOf(group)).flatMap((i) => i.files ?? []).find((r) => r.id === id);
    });
    if (!ref) throw new CloudError('no_file');
    return this.#files.open(me.key, group, ref, o);
  }
  /** 送っているもの、受け取っているもの、端末にあるもの */
  async files(group?: string): Promise<FileView[]> {
    const rows = await this.#store.tx('readonly', (tx) => tx.all('files'));
    return this.#files.view(rows.filter((f) => group === undefined || f.group === group));
  }
  /**
   * まだ送り終えていないファイルを取りやめる。そのファイルを使う、まだ送っていない書き込みも取り消し、件は前の版に戻る。
   * もう預かられていれば、何もせずに false。サーバーから失われた中身を送り直しているときは、最後の1つかもしれないので、
   * 書き込みだけを取り消して中身は残す。取り消す書き込みもなければ false
   */
  async stopFile(group: string, id: string): Promise<boolean> {
    const me = this.#me;
    if (!me) throw new CloudError('unregistered');
    const k = fileKey(group, id);
    const stopped = await this.#writeAs(me, async (tx) => {
      const f = await tx.get('files', k);
      if (f?.state !== 'unsent') return 'no';
      const outbox = await tx.all('outbox');
      const withdrawn = new Set<string>();
      for (const { k: n, op } of outbox) {
        if (op.kind !== 'put' || op.group !== group || !op.files?.includes(id)) continue;
        tx.del('outbox', n);
        withdrawn.add(op.uid);
        this.#stopped.add(op.uid);
        await unlinked(tx, group, op.files.filter((f) => f !== id), this.#now());
      }
      // 取り消した版は、「家族にする」に付けた、押した画面の版からも抜く
      for (const p of outbox) if (p.shown && p.op.group === group) tx.put('outbox', { ...p, shown: p.shown.filter(([, ver]) => !withdrawn.has(ver)) });
      // 使う版がほかにあるかを、尋ねてから送る。なければ送らずに済むので、置き場がいっぱいでも止まらない
      if (f.resend) {
        if (withdrawn.size > 0) tx.put('files', { ...f, ask: true, error: null });
        return withdrawn.size > 0 ? 'kept' : 'no';
      }
      tx.del('files', k);
      return 'dropped';
    });
    if (stopped === 'no') return false;
    if (stopped === 'kept') {
      this.#emit();
      return true;
    }
    const active = this.#files.abort(k);
    await this.#files.collect();
    this.#emit();
    if (!active) await this.#call('/v1/files/cancel', { group, id }, me.key).catch(() => undefined); // 届かなくても、7日で消える
    return true;
  }
  /**
   * 送れるファイルを送り、送信待ちの変更も送る。送るファイルがなくても、変更があれば同期する。前に、ファイルを送り終えて、
   * 使う件を送る前に止まっていることがあるため。start() を呼んでいれば、呼ばなくてよい。例外は投げない
   */
  sendFiles(): Promise<SyncOutcome> {
    return this.#sendFiles(false);
  }
  /** synced: 同期し終えたところ。送るファイルがなければ、もう同期しない */
  async #sendFiles(synced: boolean): Promise<SyncOutcome> {
    try {
      while ((await this.#files.send()) || (!synced && (await this.pendingCount()) > 0)) {
        const outcome = await this.sync();
        if (outcome !== 'ok') return outcome;
        synced = true;
      }
      return 'ok';
    } catch (e) {
      return outcomeOf(e);
    }
  }
  /** ファイルを置く場所の、使っている量と上限（全員の合計） */
  fileUsage(): Promise<UsageResponse> {
    return this.#ask('/v1/files/usage', {});
  }
  /** stopFile で取り消した変更の uid */
  readonly #stopped = new Set<string>();
  /** もう見えないファイルを、端末から消す */
  #dropFile(tx: Tx, f: StoredFile): void {
    // 控えから戻したあとは、中身を持つのがこの端末だけかもしれない。送り終えてから消す
    if (f.lost !== null) tx.put('files', { ...f, state: 'unsent', resend: true, gone: true, check: false });
    else tx.del('files', f.k);
    this.#dropped = true;
  }
  /** 消したファイルの中身を、端末の置き場から消す。大きいので、表の書き込みとは分ける */
  #dropped = false;
  async #cleanUp(): Promise<void> {
    if (!this.#dropped) return;
    this.#dropped = false;
    await this.#files.collect();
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
    if (key !== null && key === this.#me?.key) {
      const rebuilt = reply.status === 401 && !!reply.server && reply.server !== this.#me.server;
      if (rebuilt !== this.#rebuilt) {
        this.#rebuilt = rebuilt;
        this.#emit(false);
      }
    }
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
        // 端末に残さない動きでは、ファイルを送り終えるまでが「書く」のうち
        if (this.#online && (await this.#files.send())) this.#again = true;
      } while (this.#again);
      if (this.#stop) void this.#sendFiles(true);
      return 'ok';
    } catch (e) {
      return outcomeOf(e);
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
      const outbox = await sendable(tx, await tx.all('outbox'));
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
    await this.#cleanUp();
    if (res.results.length > 0 || res.rows.length > 0) this.#emit();
    // サーバーは、返事が大きくなりすぎると、途中までの結果だけを返す
    return res.more || rest > 0 || res.results.length < sent.length || !received;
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
      if (r.status === 'no_file' && op.kind === 'put' && (await this.#resendFiles(tx, p, op))) continue;
      tx.del('outbox', p.k);
      if (r.status !== 'ok') {
        const why = { k: op.uid, service: p.service, group: op.group, reason: r.status, wroteAt: op.at };
        if (op.kind === 'put') tx.put('held', { ...why, kind: 'put', id: op.id, data: op.data, scope: op.scope, ...(op.files && { files: op.files }) });
        if (op.kind === 'share' && op.scope === 'family') tx.put('held', { ...why, kind: 'share', id: '', data: null, scope: op.scope });
      }
      if (r.group) await this.#putGroup(tx, r.group, mark, true);
      if (r.item) await this.#putItem(tx, r.item, mark, true);
      else if (op.kind === 'delete' && r.status === 'ok') tx.del('items', itemKey(op.group, op.id));
      // 続けて書いた分は、いま入った版を見て書いている。控えから戻すと、どの端末が書いたかはサーバーから失われる
      if (op.kind === 'put' && r.item?.ver === op.uid) {
        for (const [uid, q] of outbox) {
          if (q.k <= p.k || !('baseVer' in q.op) || q.op.group !== op.group || q.op.id !== op.id) continue;
          const next = { ...q, op: { ...q.op, baseVer: op.uid } };
          outbox.set(uid, next);
          tx.put('outbox', next);
        }
      }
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
    await this.#checkFiles(tx);
    if (sweep) {
      for (const i of await tx.all('items')) if (i.mark !== mark) tx.del('items', i.k);
      tx.put('meta', { k: 'sweep', v: false });
    }
    return true;
  }

  /** 受け取り終えたあと、見えなくなったまとまりのものと、受け取り直したまとまりでもう使われていないものを、端末から消す */
  async #checkFiles(tx: Tx): Promise<void> {
    const files = (await tx.all('files')).filter((f) => !f.gone);
    if (files.length === 0) return;
    const { all } = await filesInUse(tx);
    const visible = new Set((await tx.all('groups')).map((g) => g.k));
    const groups = new Set(visible);
    // オフラインで作ったまとまりは、送り終えるまで groups にない
    for (const { op } of await tx.all('outbox')) groups.add(op.group);
    for (const f of files) {
      let keep = groups.has(f.group);
      if (keep && f.check) keep = (await tx.itemsOf(f.group)).some((i) => i.files?.some((r) => r.id === f.id && r.hash === f.hash));
      if (!keep && !onlyHere(f) && !(f.added && all.has(f.k))) this.#dropFile(tx, f);
      else if (f.check || (f.denied && visible.has(f.group))) tx.put('files', { ...f, check: false, denied: f.denied && !visible.has(f.group) });
    }
  }
  /** ファイルがサーバーにないと断られた。端末に中身があれば、もう一度送ってから書く。なければ false */
  async #resendFiles(tx: Tx, p: Pending, op: PutOp): Promise<boolean> {
    if ((p.misses ?? 0) >= 3) return false;
    let found = false;
    for (const id of op.files ?? []) {
      const f = await tx.get('files', fileKey(op.group, id));
      if (f?.state === 'here' || f?.denied) tx.put('files', { ...f, state: 'unsent', denied: false, resend: f.resend || f.state === 'here' });
      if (f?.state === 'here' || f?.state === 'unsent') found = true;
    }
    if (found) tx.put('outbox', { ...p, misses: (p.misses ?? 0) + 1 });
    return found;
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
    if (old && !mine) await this.#dropGroup(tx, row.group, true);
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
    // 巻き戻りで、サーバーから中身が失われていた。この端末にあれば送り直す
    for (const ref of row.files ?? []) {
      const f = ref.missing ? await tx.get('files', fileKey(row.group, ref.id)) : undefined;
      if ((f?.state === 'here' || f?.state === 'unsent') && f.hash === ref.hash) tx.put('files', { ...f, state: 'unsent', resend: true, denied: false });
    }
  }
  /** again: 見えなくなったのではなく、受け取り直すだけ。ファイルは、受け取り終えてから、まだ使われているかを見る */
  async #dropGroup(tx: Tx, group: string, again = false): Promise<void> {
    for (const i of await tx.itemsOf(group)) tx.del('items', i.k);
    tx.del('groups', group);
    const { all } = await filesInUse(tx);
    for (const f of await tx.all('files')) {
      if (f.group !== group || f.gone) continue;
      if (again) tx.put('files', { ...f, check: true });
      // まだ送っていない、自分が足したものだけは残す
      else if (!onlyHere(f) && !(f.added && all.has(f.k))) this.#dropFile(tx, f);
    }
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
          group: i.group, id: i.id, deleted: i.deleted, data: i.data, ver: i.ver, was: i.was, stamp: i.stamp, rev: i.rev, born: i.born,
          ...(i.known && { known: i.known }),
          ...(i.files && { files: i.files }),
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
          ...(i.files && { files: i.files.map((f) => f.id) }),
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
        for (const f of await tx.all('files')) {
          // 預けたはずの中身も、失われたかもしれない。残っているかを、1つずつ尋ねる
          if (f.gone || (f.state !== 'here' && !f.resend)) continue;
          tx.put('files', { ...f, state: 'unsent', resend: true, ask: f.ask || !f.resend, denied: false, lost: ownerOf(f.group) === me.person ? null : from });
        }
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

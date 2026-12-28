import type { ItemRow, Op, OpStatus, Scope, ShareOp } from '../shared/protocol.ts';

/** サーバーから届いた、まとまりの状態 */
export interface StoredGroup {
  k: string;
  service: string;
  owner: string;
  scope: Scope;
  stamp: number;
  seq: number;
  /** サーバーが付けた番号のまま。受け取り直しで seq を 0 に戻しても変えない */
  rev: number;
  /** 中身が全部届いたか。届き切るまでは画面に出さない */
  ready: boolean;
  mark: number;
}
/** サーバーから届いた、1件の状態 */
export interface StoredItem extends Omit<ItemRow, 't'> {
  k: string;
  mark: number;
  /** 前に登録していた、別のサーバーから受け取った。番号は、いまのサーバーの番号と比べられない */
  foreign?: true;
}
/** まだ送れたと確認できていない変更 */
export interface Pending {
  k: number;
  service: string;
  /** 共有の shown は、下の shown から送るときに作る */
  op: Exclude<Op, ShareOp> | Omit<ShareOp, 'shown'>;
  /** 「家族にする」なら、押した画面にあった件の ID と版。押したあとにこの端末で書いたり消したりした分は、入れ替えてある */
  shown?: [id: string, ver: string][];
  /** 一度でも送ろうとしたか。送ったかもしれない変更は、あとから書き換えない */
  tried: boolean;
  /** 続けて書いた分をまとめたときの、最初に書いた時刻 */
  since: number;
  /** ファイルがサーバーにないと断られ、送り直した回数 */
  misses?: number;
}
/** この端末にあるファイル。中身は Bodies に置く */
export interface StoredFile {
  k: string;
  group: string;
  id: string;
  size: number;
  /** 全部を読み終えるまでは null */
  hash: string | null;
  /**
   * adding : 足している途中
   * unsent : 中身は端末にあり、まだサーバーが預かったと言っていない
   * getting: 受け取っている途中
   * here   : 端末にもサーバーにもある。端末の置き場が足りなければ捨ててよい（送信待ちの変更が使っていなければ）
   */
  state: 'adding' | 'unsent' | 'getting' | 'here';
  /** 中身の置き場の名前。別のまとまりに入れ直したときは、2つのファイルが同じ中身を指す */
  body: string;
  /** この端末で足した */
  added: boolean;
  /** 最後に開いた時 */
  at: number;
  /** サーバーに届いた量 */
  sent: number;
  /** サーバーにないと分かったので、使う変更がなくても送る */
  resend: boolean;
  /** 控えから戻したあと、サーバーに残っているかを尋ねる。なくても、使う版がなければ送らない */
  ask: boolean;
  /** まとまりが見えないと断られたので、送るのをやめている。中身は端末にしかない */
  denied: boolean;
  /** 控えから戻して失われた時点の印。まとまりが見えなくなっていても、中身だけは送り直す */
  lost: string | null;
  /** まとまりは見えなくなった。送り終えたら消す。それまでも、画面には出さない */
  gone: boolean;
  /** まとまりを受け取り直している。終わったときに、まだ使われているかを見る */
  check: boolean;
  error: 'full' | 'server' | null;
}
/** 部分ごとのハッシュ。k は StoredFile の body */
export interface StoredHashes {
  k: string;
  list: string[];
}
export type HeldReason = Exclude<OpStatus, 'ok'>;
/**
 * クラウドに入れられず、この端末だけに残っているもの。
 * put は自分が書いた分。share は「家族」への切り替えで、id と data は空
 */
export interface Held {
  k: string;
  kind: 'put' | 'share';
  service: string;
  group: string;
  id: string;
  data: unknown;
  /** 書いたときの共有の状態 */
  scope: Scope;
  reason: HeldReason;
  wroteAt: number;
  /** 使っているファイルの ID */
  files?: string[];
}
export interface MetaValue {
  /** seen: 画面がどこまで届いているか。受け取り直している間は、前の印のまま */
  /** sending: ファイルを送っているタブと、その期限 */
  k: 'me' | 'token' | 'seen' | 'n' | 'mark' | 'sweep' | 'sending';
  v: unknown;
}

export interface Tables {
  groups: StoredGroup;
  items: StoredItem;
  outbox: Pending;
  held: Held;
  meta: MetaValue;
  files: StoredFile;
  hashes: StoredHashes;
}
export type Table = keyof Tables;
export const TABLES: readonly Table[] = ['groups', 'items', 'outbox', 'held', 'meta', 'files', 'hashes'];

/** 途中で失敗したら全部なかったことになる、ひとまとまりの読み書き。fn の中では tx 以外を await しない */
export interface Tx {
  get<T extends Table>(table: T, key: string | number): Promise<Tables[T] | undefined>;
  /** キーの順に全部 */
  all<T extends Table>(table: T): Promise<Tables[T][]>;
  itemsOf(group: string): Promise<StoredItem[]>;
  put<T extends Table>(table: T, value: Tables[T]): void;
  del(table: Table, key: string | number): void;
}
/**
 * ファイルの中身の置き場。大きいので、ほかの表とは別に読み書きし、書いている間も、ほかの書き込みを待たせない。
 * どこからも指されていない中身は、Cloud があとで消す
 */
export interface Bodies {
  put(k: string, body: Blob): Promise<void>;
  get(k: string): Promise<Blob | undefined>;
  keys(): Promise<string[]>;
  del(keys: string[]): Promise<void>;
}
export interface Store {
  readonly bodies: Bodies;
  tx<T>(mode: 'readonly' | 'readwrite', fn: (tx: Tx) => Promise<T>): Promise<T>;
  close(): void;
}

export const itemKey = (group: string, id: string): string => `${group}/${id}`;
export const fileKey = itemKey;

/** 端末に残さない置き場所。「オンラインだけ」の動きと、テストで使う */
export class MemoryStore implements Store {
  #tables = Object.fromEntries(TABLES.map((t) => [t, new Map()])) as unknown as Record<Table, Map<string | number, unknown>>;
  #queue: Promise<unknown> = Promise.resolve();
  readonly #bodies = new Map<string, Blob>();
  readonly bodies: Bodies = {
    put: async (k, body) => void this.#bodies.set(k, body),
    get: async (k) => this.#bodies.get(k),
    keys: async () => [...this.#bodies.keys()].sort(),
    del: async (keys) => keys.forEach((k) => this.#bodies.delete(k)),
  };

  tx<T>(_mode: 'readonly' | 'readwrite', fn: (tx: Tx) => Promise<T>): Promise<T> {
    const run = this.#queue.then(() => this.#run(fn));
    this.#queue = run.catch(() => undefined);
    return run;
  }

  async #run<T>(fn: (tx: Tx) => Promise<T>): Promise<T> {
    const undo: (() => void)[] = [];
    const write = (table: Table, key: string | number, value: unknown): void => {
      const map = this.#tables[table];
      const before = map.get(key);
      undo.push(() => (before === undefined ? map.delete(key) : map.set(key, before)));
      if (value === undefined) map.delete(key);
      else map.set(key, structuredClone(value));
    };
    const tx: Tx = {
      get: async (table, key) => structuredClone(this.#tables[table].get(key)) as never,
      all: async (table) =>
        [...this.#tables[table].entries()]
          .sort(([a], [b]) => (a < b ? -1 : 1))
          .map(([, v]) => structuredClone(v)) as never,
      itemsOf: async (group) =>
        ([...this.#tables.items.values()] as StoredItem[]).filter((i) => i.group === group).map((i) => structuredClone(i)),
      put: (table, value) => write(table, value.k, value),
      del: (table, key) => write(table, key, undefined),
    };
    try {
      return await fn(tx);
    } catch (e) {
      undo.reverse().forEach((f) => f());
      throw e;
    }
  }
  close(): void {}
}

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
}
export interface MetaValue {
  /** seen: 画面がどこまで届いているか。受け取り直している間は、前の印のまま */
  k: 'me' | 'token' | 'seen' | 'n' | 'mark' | 'sweep';
  v: unknown;
}

export interface Tables {
  groups: StoredGroup;
  items: StoredItem;
  outbox: Pending;
  held: Held;
  meta: MetaValue;
}
export type Table = keyof Tables;
export const TABLES: readonly Table[] = ['groups', 'items', 'outbox', 'held', 'meta'];

/** 途中で失敗したら全部なかったことになる、ひとまとまりの読み書き。fn の中では tx 以外を await しない */
export interface Tx {
  get<T extends Table>(table: T, key: string | number): Promise<Tables[T] | undefined>;
  /** キーの順に全部 */
  all<T extends Table>(table: T): Promise<Tables[T][]>;
  itemsOf(group: string): Promise<StoredItem[]>;
  put<T extends Table>(table: T, value: Tables[T]): void;
  del(table: Table, key: string | number): void;
}
export interface Store {
  tx<T>(mode: 'readonly' | 'readwrite', fn: (tx: Tx) => Promise<T>): Promise<T>;
  close(): void;
}

export const itemKey = (group: string, id: string): string => `${group}/${id}`;

/** 端末に残さない置き場所。「オンラインだけ」の動きと、テストで使う */
export class MemoryStore implements Store {
  #tables = Object.fromEntries(TABLES.map((t) => [t, new Map()])) as unknown as Record<Table, Map<string | number, unknown>>;
  #queue: Promise<unknown> = Promise.resolve();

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

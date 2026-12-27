import { type Bodies, type Store, type StoredItem, TABLES, type Tx } from './store.ts';

const VERSION = 1;
const BODIES = 'bodies';

const done = <T>(req: IDBRequest<T>): Promise<T> =>
  new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });

/** ブラウザの IndexedDB に残す置き場所。同じサイトのタブどうしで共有される */
export class IdbStore implements Store {
  readonly #db: IDBDatabase;
  private constructor(db: IDBDatabase) {
    this.#db = db;
    db.onversionchange = () => db.close();
  }

  static async open(name: string): Promise<IdbStore> {
    const req = indexedDB.open(name, VERSION);
    req.onupgradeneeded = () => {
      for (const t of TABLES) {
        const table = req.result.createObjectStore(t, { keyPath: 'k' });
        if (t === 'items') table.createIndex('group', 'group');
      }
      req.result.createObjectStore(BODIES);
    };
    return new IdbStore(await done(req));
  }

  /** ほかの表とは別のトランザクションにする。大きな中身を書いている間も、同期を待たせない */
  async #body<T>(mode: 'readonly' | 'readwrite', use: (table: IDBObjectStore) => IDBRequest<T>[]): Promise<T[]> {
    const t = this.#db.transaction(BODIES, mode, { durability: 'strict' });
    const finished = new Promise<void>((resolve, reject) => {
      t.oncomplete = () => resolve();
      t.onabort = () => reject(t.error ?? new DOMException('aborted', 'AbortError'));
    });
    const reqs = use(t.objectStore(BODIES));
    await finished;
    return reqs.map((r) => r.result);
  }
  readonly bodies: Bodies = {
    put: async (k, body) => void (await this.#body('readwrite', (t) => [t.put(body, k)])),
    get: async (k) => (await this.#body('readonly', (t) => [t.get(k) as IDBRequest<Blob | undefined>]))[0],
    keys: async () => (await this.#body('readonly', (t) => [t.getAllKeys()]))[0] as string[],
    del: async (keys) => void (await this.#body('readwrite', (t) => keys.map((k) => t.delete(k)))),
  };

  async tx<T>(mode: 'readonly' | 'readwrite', fn: (tx: Tx) => Promise<T>): Promise<T> {
    // strict: 書けたと返す前に、端末のディスクへ書き切る
    const t = this.#db.transaction(TABLES as string[], mode, { durability: 'strict' });
    const finished = new Promise<void>((resolve, reject) => {
      t.oncomplete = () => resolve();
      t.onabort = () => reject(t.error ?? new DOMException('aborted', 'AbortError'));
    });
    finished.catch(() => undefined);
    const tx: Tx = {
      get: (table, key) => done(t.objectStore(table).get(key)),
      all: (table) => done(t.objectStore(table).getAll()),
      itemsOf: (group) => done(t.objectStore('items').index('group').getAll(group)) as Promise<StoredItem[]>,
      put: (table, value) => void t.objectStore(table).put(value),
      del: (table, key) => void t.objectStore(table).delete(key),
    };
    let out: T;
    try {
      out = await fn(tx);
    } catch (e) {
      try {
        t.abort();
      } catch {
        // すでに終わっている
      }
      throw e;
    }
    await finished;
    return out;
  }
  close(): void {
    this.#db.close();
  }
}

import { type Store, type StoredItem, TABLES, type Tx } from './store.ts';

const VERSION = 1;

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
    };
    return new IdbStore(await done(req));
  }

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

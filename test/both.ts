import assert from 'node:assert/strict';
import { copyFileSync } from 'node:fs';
import { App } from '../src/server/app.ts';
import { type Outside, Server } from './testkit.ts';

/** 書きかえる前の TypeScript のサーバーを、Server と同じ形で呼ぶ */
export class Old {
  readonly app: App;
  constructor(path: string, outside: Outside, bytes: (size: number) => Buffer) {
    this.app = new App(path, () => outside.now, bytes);
  }
  call(path: string, authorization: string | null, raw: Buffer): { status: number; text: string } {
    const auth = authorization ?? undefined;
    const reply = (() => {
      try {
        // http.ts の respond と同じ順番
        const read = (): unknown => JSON.parse(raw.toString('utf8'));
        if (path === '/v1/register') {
          let body: unknown = null;
          try { body = read(); } catch { /* 番号が違うときと同じ返事になる */ }
          return this.app.register(body);
        }
        if (!this.app.caller(auth)) return { status: 401, body: { error: 'unauthorized' } };
        let body: unknown;
        try { body = read(); } catch { return { status: 400, body: { error: 'bad_request' } }; }
        return this.app.handle(path, this.app.caller(auth)!, body);
      } catch {
        return { status: 500, body: { error: 'internal' } };
      }
    })();
    return { status: reply.status, text: JSON.stringify(reply.body) };
  }
  get db() {
    const { db } = this.app;
    return {
      all: <T>(sql: string, ...args: (string | number | null)[]): T[] => {
        const s = db.raw.prepare(sql);
        return (s.columns().length > 0 ? s.all(...args) : Number(s.run(...args).changes)) as T[];
      },
      exec: (sql: string): void => db.raw.exec(sql),
    };
  }
}

const TABLES = {
  meta: 'key', secret: 'value', boots: 'rowid_', people: 'id', devices: 'id', codes: 'hash', groups: 'rowid', items: 'rowid', versions: 'n',
  ops: 'device, uid', seen: 'device, group_id',
};
export const dump = (all: (sql: string) => unknown): string =>
  Object.entries(TABLES).map(([t, by]) => JSON.stringify(all(`SELECT * FROM ${t} ORDER BY ${by === 'rowid_' ? 'id' : by}`))).join('\n');

/** 食い違い。通信の失敗として飲み込まれないように、ここにも残す */
export const mismatches: string[] = [];
export let compared = 0;
let restores = 0;

/** 同じ操作を両方に送り、返事と、乱数の使い方と、データベースの中身が同じかを比べる */
export class Both {
  readonly #outside: { now: number; random: { state: number } };
  readonly #old: Old;
  readonly #new: Server;
  #calls = 0;

  constructor(path: string, outside: Outside, bytes: (size: number) => Buffer) {
    if (!outside.random) throw new Error('乱数をそろえないと比べられない');
    this.#outside = outside as { now: number; random: { state: number } };
    let mine = path;
    if (path !== ':memory:') {
      // 控えは、TypeScript 版が書いたファイルと Rust 版が書いたファイルを、交互に使う。
      // TypeScript 版の控えを Rust 版で開いて、そのまま使えることも、これで見る
      mine = `${path}.${restores}.new`;
      copyFileSync(restores++ % 2 ? path : `${path}.rust`, mine);
    }
    let old!: Old;
    this.#new = this.#same('open', () => void (old = new Old(path, outside, bytes)), () => new Server(mine, outside), () => 0) as Server;
    this.#old = old;
  }
  #same<A, B>(what: string, a: () => A, b: () => B, see: (v: A | B) => unknown = (v) => v): B {
    const { random } = this.#outside;
    const before = random.state;
    const x = a();
    const after = random.state;
    random.state = before;
    const y = b();
    compared++;
    try {
      assert.deepEqual(see(y), see(x));
      assert.equal(random.state, after, '乱数の使い方');
    } catch (e) {
      mismatches.push(`${what}: ${(e as Error).message.slice(0, 2000)}`);
      throw e;
    }
    return y;
  }
  check(): void {
    this.#same('dump', () => dump((q) => this.#old.db.all(q)), () => dump((q) => this.#new.db.all(q)));
  }
  call(path: string, authorization: string | null, body: Buffer): { status: number; text: string } {
    const r = this.#same(path, () => this.#old.call(path, authorization, body), () => this.#new.call(path, authorization, body), (v) => [v.status, v.text]);
    if (++this.#calls % 40 === 0 || r.status === 500) this.check();
    return r;
  }
  readonly db = {
    all: <T>(sql: string, ...args: (string | number | null)[]): T[] => this.#same(sql, () => JSON.parse(JSON.stringify(this.#old.db.all<T>(sql, ...args))) as T[], () => this.#new.db.all<T>(sql, ...args)),
    get: <T>(sql: string, ...args: (string | number | null)[]): T | undefined => this.db.all<T>(sql, ...args)[0],
    run: (sql: string, ...args: (string | number | null)[]): number => this.db.all(sql, ...args) as unknown as number,
    exec: (sql: string): void => {
      this.#old.db.exec(sql);
      this.#new.db.exec(sql.replace(/(VACUUM INTO '[^']*)'/, "$1.rust'"));
    },
  };
  readonly accounts = {
    addPerson: (name: string, admin: boolean) => this.#same('addPerson', () => ({ id: this.#old.app.accounts.addPerson(name, admin).id }), () => this.#new.accounts.addPerson(name, admin)),
    issueCode: (person: string) => this.#same('issueCode', () => this.#old.app.accounts.issueCode(person), () => this.#new.accounts.issueCode(person), (v) => v && [v.code, v.expiresAt]),
    devices: (person: string) => this.#same('devices', () => this.#old.app.accounts.devices(person), () => this.#new.accounts.devices(person), (v) => v.map((d) => [d.id, d.name])),
    removeDevice: (device: string, person: string | null) => this.#same('removeDevice', () => this.#old.app.accounts.removeDevice(device, person), () => this.#new.accounts.removeDevice(device, person)),
  };
  readonly room = { sweep: (): void => void this.#same('sweep', () => this.#old.app.room.sweep(), () => this.#new.room.sweep(), () => 0) };
  close(): void {
    this.check();
    this.#old.app.close();
    this.#new.close();
  }
}

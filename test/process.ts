import { type ChildProcess, execFileSync, spawn } from 'node:child_process';
import { DatabaseSync, type SQLInputValue } from 'node:sqlite';
import { BIN } from './testkit.ts';

export { BIN, TESTKIT } from './testkit.ts';

export const cli = (db: string, ...args: string[]): string =>
  execFileSync(BIN, args, { env: { ...process.env, EISCLOUD_DB: db }, encoding: 'utf8' }).trim();

export const children = new Set<ChildProcess>();

/** 本物のサーバーを動かす */
export async function serve(db: string, port = 0, more: NodeJS.ProcessEnv = {}): Promise<{ child: ChildProcess; port: number; output: () => string }> {
  const env: NodeJS.ProcessEnv = { ...process.env, EISCLOUD_DB: db, EISCLOUD_PORT: String(port), ...more };
  delete env['EISCLOUD_HOST'];
  const child = spawn(BIN, ['serve'], { env, stdio: ['ignore', 'pipe', 'pipe'] });
  children.add(child);
  child.once('exit', () => children.delete(child));
  let out = '';
  child.stderr!.on('data', (d) => (out += d));
  const got = await new Promise<number>((resolve, reject) => {
    child.stdout!.on('data', (d) => {
      out += d;
      const m = /"listening","port":(\d+)/.exec(out);
      if (m) resolve(Number(m[1]));
    });
    child.once('error', reject);
    child.once('exit', () => reject(new Error(out)));
  });
  return { child, port: got, output: () => out };
}
export const kill = (c: ChildProcess, signal: NodeJS.Signals): Promise<void> =>
  new Promise((done) => {
    c.once('exit', () => done());
    c.kill(signal);
  });

/** 動いているサーバーのデータベースを、横から見る・変える */
export function side(path: string) {
  const open = <T>(use: (db: DatabaseSync) => T): T => {
    const db = new DatabaseSync(path, { timeout: 5000 });
    try {
      return use(db);
    } finally {
      db.close();
    }
  };
  const all = <T>(sql: string, ...args: SQLInputValue[]): T[] => open((db) => db.prepare(sql).all(...args) as T[]);
  return {
    all,
    get: <T>(sql: string, ...args: SQLInputValue[]): T | undefined => all<T>(sql, ...args)[0],
    run: (sql: string, ...args: SQLInputValue[]): void => open((db) => void db.prepare(sql).run(...args)),
  };
}

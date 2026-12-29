import { type ChildProcess, spawn } from 'node:child_process';
import { once } from 'node:events';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { DatabaseSync } from 'node:sqlite';
import { TESTKIT } from './testkit.ts';

/** 本物の通信で動く、Rust 版の端末。頼みごとは testkit/src/bin/eiscloud-device.rs にある */
export const DEVICE = process.env['EISCLOUD_DEVICE'] ?? join(TESTKIT, '../eiscloud-device');

export class Program {
  readonly dir: string;
  readonly child: ChildProcess;
  readonly #waiting: { done: (line: string) => void; fail: (e: Error) => void }[] = [];

  private constructor(dir: string, child: ChildProcess) {
    this.dir = dir;
    this.child = child;
    createInterface(child.stdout!).on('line', (line) => this.#waiting.shift()?.done(line));
    child.once('exit', () => this.#waiting.splice(0).forEach(({ fail }) => fail(new Error('端末が終わった'))));
  }
  /** wrap は、この端末を動かすプログラム（メモリを測るもの）と、その引数。ca は、代わりに信じる認証局の証明書 */
  static async start(dir: string, url: string, wrap: string[] = [], ca: string[] = [], binary = DEVICE): Promise<Program> {
    const [program, ...args] = [...wrap, binary, dir, url, ...ca];
    const p = new Program(dir, spawn(program!, args, { stdio: ['pipe', 'pipe', wrap.length > 0 ? 'pipe' : 'inherit'] }));
    const line = await p.#line();
    if (line !== 'ready') throw new Error(line);
    return p;
  }
  #line(): Promise<string> {
    return new Promise((done, fail) => void this.#waiting.push({ done, fail }));
  }
  /** 頼んで、答えを待つ。頼んだ順に、1つずつ答える */
  async ask(...words: (string | number)[]): Promise<string> {
    const line = this.#line();
    this.child.stdin!.write(`${words.join(' ')}\n`);
    return line;
  }
  /** 頼むだけで、待たない */
  tell(...words: (string | number)[]): void {
    this.ask(...words).catch(() => undefined);
  }
  /** 強制終了する */
  async kill(): Promise<void> {
    if (this.child.exitCode !== null || this.child.signalCode !== null) return;
    const ended = once(this.child, 'exit');
    this.child.kill('SIGKILL');
    await ended;
  }
  /** ふつうに終える */
  async end(): Promise<void> {
    const ended = once(this.child, 'exit');
    this.child.stdin!.end();
    await ended;
  }
  /** 手元の記録を見る */
  rows<T>(sql: string): T[] {
    const db = new DatabaseSync(join(this.dir, 'cloud.db'), { readOnly: true });
    try {
      return db.prepare(sql).all() as T[];
    } finally {
      db.close();
    }
  }
}

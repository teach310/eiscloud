import { execFileSync, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { closeSync, constants, mkdtempSync, openSync, readSync, rmSync, writeSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { LIMITS } from '../src/shared/protocol.ts';

const ROOT = join(import.meta.dirname, '..');
/** サーバーの実行ファイル。npm test の前に作る（npm run build:test） */
export const BIN = process.env['EISCLOUD_BIN'] ?? join(ROOT, 'target/debug/eiscloud');
export const TESTKIT = process.env['EISCLOUD_TESTKIT'] ?? join(ROOT, 'target/debug/eiscloud-testkit');

/** 時刻と乱数。サーバーと試験の側が、同じ時計と、同じ1本の乱数の並びを使う */
export interface Outside {
  now: number;
  /** 乱数の状態。null なら、本物の乱数 */
  random: { state: number } | null;
  /** ディスクの空き。なければ、いくらでもある */
  free?: number;
}
export interface FileOptions {
  /** ファイルを置くフォルダ */
  files: string;
  limit?: number;
  minFree?: number;
}
/** 部分の大きさ。小さなファイルでも、いくつにも分かれるようにする */
export const PART = 8;
type Row = Record<string, string | number | null>;
type Arg = string | number | null;

/** 試験用の入口（testkit/）との、1本の通り道。返事が来るまで待つので、試験の順番が入れ替わらない */
class Pipe {
  readonly #to: number;
  readonly #from: number;

  constructor() {
    const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
    // 読む側と書く側の両方を、相手を待たずに開く。どちらかのプロセスが終わると、残った側に「終わり」が届く
    const pipe = (name: string): [number, number] => {
      const path = join(dir, name);
      execFileSync('mkfifo', ['-m', '600', path]);
      const both = openSync(path, constants.O_RDWR);
      const ends: [number, number] = [openSync(path, constants.O_RDONLY), openSync(path, constants.O_WRONLY)];
      closeSync(both);
      return ends;
    };
    const [stdin, to] = pipe('to');
    const [from, stdout] = pipe('from');
    const child = spawn(TESTKIT, [], { stdio: [stdin, stdout, 'inherit'] });
    child.on('error', () => undefined); // 起動できないと、はじめの返事が「終わり」になる
    child.unref();
    closeSync(stdin);
    closeSync(stdout);
    rmSync(dir, { recursive: true });
    this.#to = to;
    this.#from = from;
  }
  #read(size: number): Buffer {
    const out = Buffer.allocUnsafe(size);
    for (let at = 0; at < size;) {
      const n = readSync(this.#from, out, at, size - at, null);
      if (n === 0) throw new Error(`試験用のサーバーが動いていない（${TESTKIT}）。npm run build:test で作る`);
      at += n;
    }
    return out;
  }
  ask(header: object, body: Buffer): { status: number; random: number; text: string } {
    const h = Buffer.from(JSON.stringify(header));
    const lengths = Buffer.alloc(8);
    lengths.writeUInt32LE(h.length, 0);
    lengths.writeUInt32LE(body.length, 4);
    const all = Buffer.concat([lengths, h, body]);
    for (let at = 0; at < all.length;) at += writeSync(this.#to, all, at);
    const head = this.#read(12);
    return { status: head.readUInt32LE(0), random: head.readUInt32LE(8), text: this.#read(head.readUInt32LE(4)).toString() };
  }
}
let pipe: Pipe | undefined;
let worlds = 0;

/** Rust のサーバーの中身を、HTTP を通さずに直接呼ぶ */
export class Server {
  readonly #world = worlds++;
  readonly #outside: Outside;

  constructor(path: string, outside: Outside, files: FileOptions) {
    this.#outside = outside;
    this.#ask('open', { path, limit: 1e9, minFree: 0, part: PART, ...files });
  }
  #send(op: string, more: object, body: Buffer = Buffer.alloc(0)): { status: number; text: string } {
    const { now, random, free } = this.#outside;
    const header = { op, world: this.#world, now, random: random?.state ?? null, ...(free === undefined ? {} : { free }), pageRows: LIMITS.pageRows, ...more };
    const r = (pipe ??= new Pipe()).ask(header, body);
    if (random) random.state = r.random;
    return r;
  }
  #ask<T>(op: string, more: object = {}): T {
    const { status, text } = this.#send(op, more);
    if (status !== 200) throw new Error(`${op}: ${text}`);
    return JSON.parse(text) as T;
  }
  /** 本文を読み切ったあとの、リクエスト1つ */
  call(path: string, authorization: string | null, body: Buffer): { status: number; text: string } {
    const r = this.#send('call', { path, authorization }, body);
    return r.status === 1 ? { status: 500, text: '{"error":"internal"}' } : r;
  }
  /** ファイルの1つの部分を送る */
  part(authorization: string | null, h: { group: string; id: string; n: number; hash: string }, body: Buffer): { status: number; text: string } {
    return this.#send('part', { authorization, ...h }, body);
  }
  /** ファイルを受け取る。中身は16進の文字 */
  file(authorization: string | null, h: { group: string; id: string; hash: string }): { status: number; text: string } {
    return this.#send('get', { authorization, ...h });
  }
  readonly db = {
    all: <T = Row>(sql: string, ...args: Arg[]): T[] => this.#ask('sql', { sql, args }),
    get: <T = Row>(sql: string, ...args: Arg[]): T | undefined => this.db.all<T>(sql, ...args)[0],
    run: (sql: string, ...args: Arg[]): number => this.#ask('sql', { sql, args }),
    exec: (sql: string): void => this.#ask('sql', { sql }),
  };
  readonly accounts = {
    addPerson: (name: string, admin: boolean): { id: string } => this.#ask('addPerson', { name, admin }),
    issueCode: (person: string): { code: string; expiresAt: number } | null => this.#ask('issueCode', { person }),
    devices: (person: string): { id: string; name: string }[] =>
      this.db.all('SELECT id, name FROM devices WHERE person = ? ORDER BY created_at, id', person),
    removeDevice: (device: string, person: string | null): boolean => this.#ask('removeDevice', { device, person }),
  };
  readonly room = { sweep: (): void => this.#ask('sweep') };
  close(): void {
    this.#ask('close');
  }
}

export const secureRandom = (size: number): Buffer => randomBytes(size);

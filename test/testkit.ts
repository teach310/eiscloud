import { execFileSync, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { closeSync, constants, mkdtempSync, openSync, readSync, rmSync, writeSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { LIMITS } from '../src/shared/protocol.ts';
import { TEST_KEY } from './sealed.ts';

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
/** testkit/src/client.rs に頼む */
export function askClient(op: string, header: object, body = ''): { random: number; text: string } {
  const { status, random, text } = (pipe ??= new Pipe()).ask({ op: `client:${op}`, ...header }, Buffer.from(body));
  if (status !== 200) throw new Error(`${op}: ${text}`);
  return { random, text };
}

/** Rust のサーバーの中身を、HTTP を通さずに直接呼ぶ */
export class Server {
  readonly #world = worlds++;
  readonly #outside: Outside;
  /** サーバーの目印 */
  readonly id: string;

  constructor(path: string, outside: Outside, files: FileOptions) {
    this.#outside = outside;
    this.id = this.#ask('open', { path, limit: 1e9, minFree: 0, part: PART, ...files });
  }
  /** 控えの途中で頼むときの形 */
  header(op: string, more: object = {}): string {
    const { now, free } = this.#outside;
    return JSON.stringify({ op, world: this.#world, now, random: null, ...(free === undefined ? {} : { free }), pageRows: LIMITS.pageRows, ...more });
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
    addPerson: (name: string, admin: boolean, id: string | null = null): { id: string } => this.#ask('addPerson', { name, admin, id }),
    cancelPerson: (person: string): boolean => this.#ask('cancelPerson', { person }),
    issueCode: (person: string): { code: string; expiresAt: number } | null => this.#ask('issueCode', { person }),
    /** まだつないでいない人は、いないものとして扱う */
    has: (person: string): boolean => this.db.get('SELECT 1 FROM people WHERE id = ? AND waiting = 0', person) !== undefined,
    issueRebuild: (name: string, admin = false): { code: string; expiresAt: number } => this.#ask('issueRebuild', { name, admin }),
    devices: (person: string): { id: string; name: string }[] =>
      this.db.all('SELECT id, name FROM devices WHERE person = ? ORDER BY created_at, id', person),
    removeDevice: (device: string, person: string | null): boolean => this.#ask('removeDevice', { device, person }),
  };
  readonly room = { sweep: (): void => this.#ask('sweep') };
  close(): void {
    this.#ask('close');
  }
}

/** 控えの途中で起こすこと。回数は、フォルダの読み書きを頼んだ数 */
export interface Trouble {
  /** この回から先は、全部失敗する（強制終了と同じ）。onlyTo なら、控えの置き場所だけ（つなぎが切れた） */
  die?: number;
  onlyTo?: boolean;
  /** 控えの置き場所への、この回目の書き込みで、中身が変わる */
  flip?: number;
  /** 控えの置き場所から読むとき、from 回目から to 回目まで、名前が end で終わるものは、読めない（blind）か、中身が1文字違う */
  lies?: { from?: number; to?: number; end?: string; blind?: boolean }[];
  /** 控えの置き場所に、あと書ける量 */
  room?: number;
  /** この回のときに、動いているサーバーに頼むこと */
  then?: { at: number; header: string; body?: string }[];
}
/** 控えのフォルダにあった、見慣れないもの */
export interface Strange { kind: string; path: string }
export interface BackupReport {
  ok: boolean; saved: boolean; error: string | null; strange: Strange | null; at: string; files: number; bytes: number; added: number; addedBytes: number;
  checkedBytes: number; repaired: number; broken: number; damaged: number; unread: number; clock: boolean; dropped: number; total: number; lastOk: string | null; keyChecked: string | null;
}
/** key は、控えの鍵の文字。省くと、試験用の鍵 */
interface Places { path: string; files: string; to: string; now: number; key?: string; part?: number }
function keep<T>(op: string, places: Places, more: object): T & { steps: number } {
  const { status, text } = (pipe ??= new Pipe()).ask({ op, world: -1, part: PART, key: TEST_KEY, ...places, ...more }, Buffer.alloc(0));
  if (status !== 200) throw new Error(`${op}: ${text}`);
  const { steps, result } = JSON.parse(text) as { steps: number; result: T };
  return { ...result, steps };
}
/** 控えの下位コマンドの中身を、直接呼ぶ */
export const tool = {
  backup: (p: Places, more: Trouble & { new?: boolean; limit?: number; days?: number; weeks?: number } = {}) => keep<BackupReport>('backup', p, more),
  restore: (p: Places, more: Trouble & { name?: string; lacking?: boolean } = {}) =>
    keep<{ error: string | null; strange?: Strange; name: string; newer: number; later: string | null; files: number; lacking: number }>('restore', p, more),
  finish: (p: Places, more: Trouble = {}) => keep<{ error: string | null }>('finish', p, more),
  check: (p: Places, more: Trouble & { name?: string } = {}) =>
    keep<{ error: string | null; name: string; newer: number; later: string | null; files: number; lacking: number; badDb: boolean; bad: number; unread: number; badMark: boolean }>('check', p, more),
  list: (p: Places) => keep<{ error: string | null; names: string[]; damaged: number; unread: number }>('backups', p, {}),
};

export const secureRandom = (size: number): Buffer => randomBytes(size);

import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { type TestContext, test } from 'node:test';
import { Program } from './device.ts';
import { cli, kill, serve } from './process.ts';
import { TESTKIT } from './testkit.ts';

// eisdrive の見直しを、本物の通信で、本物のサーバーにつなぐ（drive-link/）

const DRIVE = join(TESTKIT, '../eisdrive-device');
const MB = 1024 * 1024;

/** 端末とフォルダ。時計は、見直すたびに進める（消すのを保留する時間などを、待たずに越える） */
class Pc {
  program: Program;
  readonly folder: string;
  readonly #start: () => Promise<Program>;
  #later = 0;
  private constructor(dir: string, start: () => Promise<Program>, program: Program) {
    this.folder = join(dir, 'folder');
    this.#start = start;
    this.program = program;
  }
  static async open(dir: string, start: () => Promise<Program>, code: string): Promise<Pc> {
    const program = await start();
    assert.equal(await program.ask('register', code), 'ok');
    return new Pc(dir, start, program);
  }
  /** 送れていない変更と、断られた件の数を返す */
  async look(): Promise<{ done: number; pending: number; held: number }> {
    this.#later += 40_000;
    const answer = await this.program.ask('look', this.#later);
    const [done, pending, held] = answer.split(' ').map(Number) as [number, number, number];
    assert.ok(!Number.isNaN(held), answer);
    return { done, pending, held };
  }
  /** at で強制終了するまで見直して、開き直す */
  async dieAt(at: 'send' | 'receive' | 'put'): Promise<void> {
    assert.equal(await this.program.ask('die', at), 'ok');
    const ended = once(this.program.child, 'exit');
    const died = (): boolean => this.program.child.signalCode !== null || this.program.child.exitCode !== null;
    const end = Date.now() + 30_000;
    while (!died()) {
      assert.ok(Date.now() < end, `${at} で終わらない`);
      await this.look().catch(() => undefined);
      await sleep(20);
    }
    await ended.catch(() => undefined);
    assert.equal(this.program.child.signalCode, 'SIGABRT');
    this.program = await this.#start();
  }
  path(name: string): string {
    return join(this.folder, name);
  }
}

const sleep = (ms: number): Promise<void> => new Promise((done) => setTimeout(done, ms));

/** フォルダの中身。名前と、中身のハッシュ */
function snapshot(folder: string, under = ''): Record<string, string> {
  const out: Record<string, string> = {};
  for (const e of readdirSync(join(folder, under), { withFileTypes: true })) {
    if (under === '' && e.name === '.eisdrive') continue;
    const name = under === '' ? e.name : `${under}/${e.name}`;
    if (e.isDirectory()) {
      out[`${name}/`] = '';
      Object.assign(out, snapshot(folder, name));
    } else out[name] = createHash('sha256').update(readFileSync(join(folder, name))).digest('hex');
  }
  return out;
}
const hash = (data: string | Buffer): string => createHash('sha256').update(data).digest('hex');

/** 両方のフォルダが want になって、送るものがなくなるまで見直す */
async function same(pcs: Pc[], want: Record<string, string>): Promise<void> {
  const end = Date.now() + 40_000;
  let calm = 0;
  while (calm < 3) {
    let quiet = true;
    for (const pc of pcs) {
      const { done, pending, held } = await pc.look();
      quiet &&= done === 0 && pending === 0 && held === 0;
    }
    const all = pcs.map((pc) => snapshot(pc.folder));
    quiet &&= all.every((got) => JSON.stringify(sorted(got)) === JSON.stringify(sorted(want)));
    calm = quiet ? calm + 1 : 0;
    if (Date.now() > end) assert.deepEqual(all.map(sorted), pcs.map(() => sorted(want)));
    await sleep(120);
  }
}
const sorted = (o: Record<string, string>): [string, string][] => Object.entries(o).sort(([a], [b]) => (a < b ? -1 : 1));

async function site(t: TestContext) {
  const dir = mkdtempSync(join(tmpdir(), 'eisdrive-device-'));
  const db = join(dir, 'x.db');
  const person = cli(db, 'person', 'add', 'one', '--admin');
  const env = { EISCLOUD_FREE_GB: '0' };
  let { child, port } = await serve(db, 0, env);
  const programs: Program[] = [];
  t.after(async () => {
    for (const p of programs) await p.kill();
    await kill(child, 'SIGKILL');
    rmSync(dir, { recursive: true, force: true });
  });
  return {
    pc: (name: string): Promise<Pc> => {
      const base = join(dir, name);
      mkdirSync(base);
      const start = async (): Promise<Program> => {
        const p = await Program.start(base, `http://127.0.0.1:${port}`, [], [], DRIVE);
        programs.push(p);
        return p;
      };
      return Pc.open(base, start, cli(db, 'code', person));
    },
    stop: (): Promise<void> => kill(child, 'SIGKILL'),
    start: async (): Promise<void> => void ({ child } = await serve(db, port, env)),
  };
}

test('2台で、作る、直す、名前を変える、消す。サーバーが止まっている間の変更も、動けば届く', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  const big = randomBytes(9 * MB + 5);
  writeFileSync(one.path('a.txt'), 'a');
  writeFileSync(one.path('keep1'), '1');
  writeFileSync(one.path('keep2'), '2');
  writeFileSync(one.path('keep3'), '3');
  writeFileSync(one.path('empty'), '');
  mkdirSync(one.path('dir'));
  writeFileSync(one.path('dir/in.txt'), 'in');
  writeFileSync(one.path('big.bin'), big);
  const kept = { keep1: hash('1'), keep2: hash('2'), keep3: hash('3') };
  await same([one, two], { ...kept, 'a.txt': hash('a'), empty: hash(''), 'dir/': '', 'dir/in.txt': hash('in'), 'big.bin': hash(big) });

  writeFileSync(two.path('a.txt'), 'edited');
  renameSync(two.path('dir'), two.path('renamed'));
  renameSync(two.path('big.bin'), two.path('renamed/big.bin'));
  rmSync(two.path('empty'));
  await same([one, two], { ...kept, 'a.txt': hash('edited'), 'renamed/': '', 'renamed/in.txt': hash('in'), 'renamed/big.bin': hash(big) });

  await s.stop();
  writeFileSync(one.path('offline.txt'), 'written while down');
  writeFileSync(one.path('a.txt'), 'edited while down');
  rmSync(two.path('renamed'), { recursive: true });
  for (let i = 0; i < 5; i++) {
    await one.look();
    await two.look();
    await sleep(120);
  }
  assert.equal(readFileSync(one.path('a.txt'), 'utf8'), 'edited while down');
  await s.start();
  await same([one, two], { ...kept, 'a.txt': hash('edited while down'), 'offline.txt': hash('written while down') });
});

test('送っている途中、put の直後、受け取っている途中に強制終了しても、開き直せば同じになる', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  const big = randomBytes(9 * MB + 5);
  writeFileSync(one.path('big.bin'), big);
  await one.dieAt('send');
  assert.equal(hash(readFileSync(one.path('big.bin'))), hash(big));
  await two.dieAt('receive');
  await same([one, two], { 'big.bin': hash(big) });

  writeFileSync(one.path('small.txt'), 'put then die');
  writeFileSync(one.path('big.bin'), 'changed then die');
  await one.dieAt('put');
  assert.equal(readFileSync(one.path('small.txt'), 'utf8'), 'put then die');
  assert.equal(readFileSync(one.path('big.bin'), 'utf8'), 'changed then die');
  await same([one, two], { 'small.txt': hash('put then die'), 'big.bin': hash('changed then die') });
});

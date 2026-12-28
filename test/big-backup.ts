/**
 * 件1万と、大きなファイルで、控えを取る、別の場所に戻す、起動する、中身を比べる、までを通し、速さとメモリを測る。
 * 使い方: npm run test:big（big.ts のあとに動く）。作ったものは、終わったら消す
 */
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createCipheriv, createHash, randomBytes } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeSync, openSync, closeSync, openAsBlob } from 'node:fs';
import { join } from 'node:path';
import { parseArgs } from 'node:util';
import { Cloud } from '../src/client/index.ts';
import { MemoryStore } from '../src/client/store.ts';
import { LIMITS } from '../src/shared/protocol.ts';
import { BIN, children, cli, kill, serve } from './process.ts';
import { TEST_KEY } from './sealed.ts';
import type { BackupReport } from './testkit.ts';

const { values } = parseArgs({ options: { gb: { type: 'string', default: '2' }, items: { type: 'string', default: '10000' } } });
const MB = 1e6;
// /tmp はメモリの上のことがあるので、使わない
const base = join(import.meta.dirname, '../target');
mkdirSync(base, { recursive: true });
const dir = mkdtempSync(join(base, 'big-'));
process.on('exit', () => {
  for (const c of children) c.kill('SIGKILL'); // 途中で失敗しても、サーバーを残さない
  rmSync(dir, { recursive: true, force: true });
});
for (const signal of ['SIGINT', 'SIGTERM'] as const) process.on(signal, () => process.exit(1));

/** root は、部分ごとのハッシュをつなげたもののハッシュ */
interface Made { blob: Blob; hash: string; root: string }
const made = new Map<string, Made>();
const zeros = Buffer.alloc(LIMITS.partBytes);
const sha = (b: Buffer | string): string => createHash('sha256').update(b).digest('hex');
async function make(size: number): Promise<Made> {
  const path = join(dir, 'source');
  const cipher = createCipheriv('aes-128-ctr', randomBytes(16), randomBytes(16));
  const hash = createHash('sha256');
  const to = openSync(path, 'w');
  let parts = '';
  for (let left = size; left > 0; left -= zeros.length) {
    const piece = cipher.update(zeros.subarray(0, Math.min(left, zeros.length)));
    hash.update(piece);
    parts += sha(piece);
    writeSync(to, piece);
  }
  closeSync(to);
  return { blob: await openAsBlob(path), hash: hash.digest('hex'), root: sha(parts) };
}
const seconds = (from: number): string => `${((performance.now() - from) / 1000).toFixed(1)} 秒`;
const [db, to, other] = [join(dir, 'data', 'x.db'), join(dir, 'backup'), join(dir, 'other', 'x.db')];
mkdirSync(to);
const person = cli(db, 'person', 'add', 'one', '--admin');
let s = await serve(db, 0, { EISCLOUD_FREE_GB: '1' });
async function device(at: string, port: number): Promise<{ cloud: Cloud; key: string }> {
  const store = new MemoryStore();
  const cloud = await Cloud.open({ url: `http://127.0.0.1:${port}`, store });
  await cloud.register(cli(at, 'code', person), 'd');
  return { cloud, key: ((await store.tx('readonly', (tx) => tx.get('meta', 'me')))!.v as { key: string }).key };
}

/** コマンドを動かし、いちばん多く使ったメモリ（RSS）を測る */
async function run(at: string, ...args: string[]): Promise<{ out: string; code: number | null; peak: number; ms: number }> {
  const from = performance.now();
  const child = spawn(BIN, args, { env: { ...process.env, EISCLOUD_DB: at, ...(args.includes('--key-stdin') ? { EISCLOUD_BACKUP_KEY: '' } : {}) }, stdio: ['pipe', 'pipe', 'inherit'] });
  child.stdin.end(TEST_KEY); // 使うのは --key-stdin のときだけ
  let [out, peak] = ['', 0];
  child.stdout.on('data', (d) => (out += d));
  const look = setInterval(() => {
    try {
      peak = Math.max(peak, Number(/VmHWM:\s+(\d+)/.exec(readFileSync(`/proc/${child.pid}/status`, 'utf8'))?.[1] ?? 0) / 1024);
    } catch {
      // 終わった
    }
  }, 5);
  const code = await new Promise<number | null>((done) => child.once('close', done));
  clearInterval(look);
  return { out, code, peak, ms: performance.now() - from };
}
/** 控えを取っている間、別の端末が小さな変更を書き続ける */
let small = 0;
async function backup(name: string): Promise<BackupReport> {
  const d = await device(db, s.port);
  await d.cloud.sync();
  const times: number[] = [];
  let busy = true;
  const syncing = (async () => {
    while (busy) {
      await d.cloud.write((w) => w.put(notes, `small${small}`, small++));
      const t = performance.now();
      assert.equal(await d.cloud.sync(), 'ok');
      times.push(performance.now() - t);
      await new Promise((done) => setTimeout(done, 20));
    }
  })();
  const { out, code, peak, ms } = await run(db, 'backup', to, '--new');
  busy = false;
  await syncing;
  const r = JSON.parse(out) as BackupReport;
  assert.deepEqual([code, r.ok, r.broken, r.damaged], [0, true, 0, 0], out);
  times.sort((a, b) => a - b);
  console.log(`${name}: ${(ms / 1000).toFixed(1)} 秒、写したファイル ${(r.addedBytes / MB).toFixed(0)} MB、読み直し ${(r.checkedBytes / MB).toFixed(0)} MB、メモリ（RSS）の最大 ${peak.toFixed(1)} MB`);
  console.log(`  その間の、1件書く同期: 真ん中 ${times[times.length >> 1]!.toFixed(1)}ms、一番遅いもの ${times.at(-1)!.toFixed(0)}ms（${times.length} 回）`);
  return r;
}

const one = await device(db, s.port);
const notes = await one.cloud.write((w) => w.createGroup('notes', 'private'));
const count = Number(values.items);
for (let i = 0; i < count; i += 500) {
  await one.cloud.write((w) => {
    for (let k = i; k < Math.min(count, i + 500); k++) w.put(notes, `n${k}`, { title: `件 ${k}`, body: randomBytes(100 + (k % 7) * 100).toString('hex') });
  });
  // 作り終えるまで黙っていると10秒を超え、サーバーが接続を閉じるのと、はじめの送信が重なることがある
  assert.equal(await one.cloud.sync(), 'ok');
}
async function add(size: number): Promise<void> {
  const file = await make(size);
  const id = await one.cloud.addFile(notes, file.blob);
  await one.cloud.write((w) => w.put(notes, `file${made.size}`, 'x', [id]));
  made.set(id, file);
  assert.equal(await one.cloud.sendFiles(), 'ok');
  assert.equal(await one.cloud.sync(), 'ok');
}
// 半分は1つの大きなもの、残りは写真くらいの大きさ
const total = Number(values.gb) * 1000 * MB;
await add(total / 2);
for (let left = total / 2; left > 0; left -= 5 * MB) await add(Math.min(left, 5 * MB));
console.log(`件 ${count}、ファイル ${made.size} 個（${values.gb} GB）、データベース ${(statSync(db).size / MB).toFixed(0)} MB`);

const first = await backup('はじめての控え');
assert.equal(first.addedBytes, total);
await add(20 * MB);
const second = await backup('2回目（20 MB 増えた）');
assert.equal(second.addedBytes, 20 * MB);
assert.ok(second.checkedBytes < (total / 30) * 2 + total / 2 + statSync(db).size * 4, '読み直しが多すぎる');
const third = await backup('3回目（増えていない）');
assert.equal(third.addedBytes, 0);

await kill(s.child, 'SIGTERM');
mkdirSync(join(dir, 'other'));
const done = await run(other, 'restore', to, '--key-stdin');
assert.equal(done.code, 0);
console.log(`別の場所へ戻す: ${(done.ms / 1000).toFixed(1)} 秒、メモリ（RSS）の最大 ${done.peak.toFixed(1)} MB`);
const from = performance.now();
s = await serve(other, 0, { EISCLOUD_FREE_GB: '1' });
const fresh = await device(other, s.port);
assert.equal(await fresh.cloud.sync(), 'ok');
const got = new Map((await fresh.cloud.items('notes')).map((i) => [i.id, i]));
let compared = 0;
for (const want of await one.cloud.items('notes')) {
  assert.deepEqual(got.get(want.id)?.data, want.data);
  for (const f of want.files ?? []) {
    assert.equal(got.get(want.id)!.files![0]!.missing, false);
    const headers = { authorization: `Bearer ${fresh.key}`, 'x-group': notes, 'x-file': f.id, 'x-hash': made.get(f.id)!.root };
    const res = await fetch(`http://127.0.0.1:${s.port}/v1/files/get`, { headers });
    assert.equal(res.status, 200);
    const hash = createHash('sha256');
    for await (const chunk of res.body!) hash.update(chunk);
    assert.equal(hash.digest('hex'), made.get(f.id)!.hash);
  }
  compared++;
}
assert.ok(compared >= count + made.size);
console.log(`起動して、${compared} 件と、ファイル ${made.size} 個の中身が、全部同じ（${seconds(from)}）`);
await kill(s.child, 'SIGTERM');

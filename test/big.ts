/**
 * 大きなファイルで、途中で止めて続きから送れることと、速さとメモリを測る。
 * 使い方: npm run test:big -- [--gb 2]。作ったものは、終わったら消す
 */
import assert from 'node:assert/strict';
import { createCipheriv, createHash, randomBytes } from 'node:crypto';
import { createWriteStream, mkdirSync, mkdtempSync, openAsBlob, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { pipeline } from 'node:stream/promises';
import { parseArgs } from 'node:util';
import { Cloud } from '../src/client/index.ts';
import { MemoryStore } from '../src/client/store.ts';
import { LIMITS } from '../src/shared/protocol.ts';
import { cli, kill, serve } from './process.ts';

const { values } = parseArgs({ options: { gb: { type: 'string', default: '2' } } });
const GB = 1e9;
// /tmp はメモリの上のことがあるので、使わない
const base = join(import.meta.dirname, '../target');
mkdirSync(base, { recursive: true });
const dir = mkdtempSync(join(base, 'big-'));
process.on('exit', () => rmSync(dir, { recursive: true, force: true }));
for (const signal of ['SIGINT', 'SIGTERM'] as const) process.on(signal, () => process.exit(1));

/** root は、部分ごとのハッシュをつなげたもののハッシュ */
interface Made {
  path: string;
  hash: string;
  root: string;
}
const sha = (b: Buffer | string): string => createHash('sha256').update(b).digest('hex');
const zeros = Buffer.alloc(LIMITS.partBytes);
async function make(name: string, size: number): Promise<Made> {
  const path = join(dir, name);
  const cipher = createCipheriv('aes-128-ctr', randomBytes(16), randomBytes(16));
  const hash = createHash('sha256');
  let parts = '';
  await pipeline(async function* () {
    for (let left = size; left > 0; left -= zeros.length) {
      const piece = cipher.update(zeros.subarray(0, Math.min(left, zeros.length)));
      hash.update(piece);
      parts += sha(piece);
      yield piece;
    }
  }, createWriteStream(path));
  return { path, hash: hash.digest('hex'), root: sha(parts) };
}
const memory = (pid: number, name = 'VmHWM'): number => Number(new RegExp(`${name}:\\s+(\\d+)`).exec(readFileSync(`/proc/${pid}/status`, 'utf8'))![1]) / 1024;
const mb = (n: number): string => `${n.toFixed(1)} MB`;
const speed = (bytes: number, from: number): string => `${(bytes / 1e6 / ((performance.now() - from) / 1000)).toFixed(0)} MB/秒`;

const db = join(dir, 'x.db');
const person = cli(db, 'person', 'add', 'one', '--admin');
let s = await serve(db);
const { port } = s;
const url = `http://127.0.0.1:${port}`;
const pid = (): number => s.child.pid!;
await new Promise((done) => setTimeout(done, 1000));
console.log(`起動直後: ${mb(memory(pid(), 'VmRSS'))}`);

async function device(name: string): Promise<{ cloud: Cloud; key: string }> {
  const store = new MemoryStore();
  const cloud = await Cloud.open({ url, store });
  await cloud.register(cli(db, 'code', person), name);
  await cloud.sync();
  return { cloud, key: ((await store.tx('readonly', (tx) => tx.get('meta', 'me')))!.v as { key: string }).key };
}
async function attach(cloud: Cloud, path: string): Promise<{ group: string; id: string }> {
  const group = await cloud.write((w) => w.createGroup('things', 'private'));
  const id = await cloud.addFile(group, await openAsBlob(path));
  await cloud.write((w) => w.put(group, 'a', 'x', [id]));
  return { group, id };
}
/** 受け取りながらハッシュを計算する。ためない */
async function receive(d: { cloud: Cloud; key: string }, at: { group: string; id: string }, hash: string, cutAt = Infinity): Promise<string> {
  const [item] = await d.cloud.items('things', at.group);
  assert.equal(item!.files![0]!.missing, false);
  const all = createHash('sha256');
  let got = 0;
  while (got < item!.files![0]!.size!) {
    const headers = { authorization: `Bearer ${d.key}`, 'x-group': at.group, 'x-file': at.id, 'x-hash': hash, ...(got > 0 ? { range: `bytes=${got}-` } : {}) };
    const res = await fetch(`${url}/v1/files/get`, { headers });
    assert.equal(res.status, got > 0 ? 206 : 200);
    for await (const chunk of res.body!) {
      all.update(chunk);
      got += chunk.length;
      if (got >= cutAt) {
        cutAt = Infinity;
        break; // 途中で切って、続きから受け取る
      }
    }
  }
  return all.digest('hex');
}

{
  const size = Number(values.gb) * GB;
  const file = await make('one', size);
  const d = await device('one');
  const at = await attach(d.cloud, file.path);
  await d.cloud.sync();
  let [from, killed] = [performance.now(), 0];
  const sending = d.cloud.sendFiles();
  while (((await d.cloud.files())[0]?.done ?? 0) < size * 0.4) await new Promise((done) => setTimeout(done, 20));
  let most = memory(pid());
  await kill(s.child, 'SIGKILL');
  assert.equal(await sending, 'offline');
  killed = (await d.cloud.files())[0]!.done;
  assert.ok(killed >= size * 0.4);
  s = await serve(db, port);
  // 送っている間の、小さな同期の速さ
  const small = await device('small');
  const group = await small.cloud.write((w) => w.createGroup('notes', 'private'));
  const times: number[] = [];
  let busy = true;
  const syncing = (async () => {
    for (let i = 0; busy; i++) {
      await small.cloud.write((w) => w.put(group, `i${i}`, i));
      const t = performance.now();
      assert.equal(await small.cloud.sync(), 'ok');
      times.push(performance.now() - t);
      await new Promise((done) => setTimeout(done, 50));
    }
  })();
  assert.equal(await d.cloud.sendFiles(), 'ok');
  busy = false;
  await syncing;
  assert.equal(await d.cloud.pendingCount(), 0);
  times.sort((a, b) => a - b);
  console.log(`${values.gb}GB を送る: ${speed(size, from)}。${mb(killed / 1e6)} で強制終了し、続きから送った`);
  console.log(`その間の、1件書く同期: 真ん中 ${times[times.length >> 1]!.toFixed(1)}ms、一番遅いもの ${times.at(-1)!.toFixed(0)}ms（${times.length} 回）`);
  from = performance.now();
  assert.equal(await receive(d, at, file.root, size * 0.3), file.hash);
  console.log(`受け取る: ${speed(size, from)}。途中で切り、続きから受け取った。中身は同じ`);
  most = Math.max(most, memory(pid()));
  console.log(`サーバーのメモリ（RSS）の最大: ${mb(most)}`);
  assert.equal((await d.cloud.fileUsage()).used, size);
}
{
  await kill(s.child, 'SIGTERM');
  s = await serve(db, port);
  const size = (Number(values.gb) * GB) / 8;
  // 登録番号は、人ごとに最後に出した1つだけが使えるので、順番に登録する
  const all = [];
  for (let i = 0; i < 4; i++) all.push({ d: await device(`d${i}`), first: await make(`a${i}`, size), second: await make(`b${i}`, size) });
  const from = performance.now();
  await Promise.all(
    all.map(async ({ d, first, second }) => {
      const at = await attach(d.cloud, first.path);
      assert.equal(await d.cloud.sync(), 'ok');
      assert.equal(await d.cloud.sendFiles(), 'ok');
      const next = await attach(d.cloud, second.path);
      // 送りながら、受け取る
      const [hash, sent] = await Promise.all([receive(d, at, first.root), d.cloud.sendFiles()]);
      assert.deepEqual([hash, sent], [first.hash, 'ok']);
      assert.equal(await receive(d, next, second.root), second.hash);
    }),
  );
  console.log(`4台が同時に ${mb((size * 2) / 1e6)} ずつ送って受け取る: 全部で ${speed(size * 16, from)}、メモリ（RSS）の最大 ${mb(memory(pid()))}`);
}
await kill(s.child, 'SIGTERM');

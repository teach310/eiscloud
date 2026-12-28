import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { createReadStream, createWriteStream, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { parseArgs } from 'node:util';
import { Program } from './device.ts';
import { cli, kill, serve } from './process.ts';
import { Authority, front } from './tls.ts';

// Rust 版の端末のメモリと速さを、本物の通信で測る。たくさんの件と、大きなファイル。
// 場面ごとに別のプロセスにして、最大のメモリを OS に聞く。--https なら、https で受けるものを間に置く

const { values } = parseArgs({ options: { gb: { type: 'string', default: '2' }, items: { type: 'string', default: '100000' }, https: { type: 'boolean', default: false } } });
const MB = 1024 * 1024;
const size = Math.round(Number(values.gb) * 64) * 16 * MB;
const items = Number(values.items);
const mac = process.platform === 'darwin';
const dir = mkdtempSync(join(tmpdir(), 'eiscloud-big-client-'));
const db = join(dir, 'data', 'x.db');
const person = cli(db, 'person', 'add', 'one', '--admin');
let { child, port } = await serve(db);
const authority = values.https ? new Authority(join(dir, 'ca')) : null;
const tls = authority && (await front(port, authority.server('localhost')));
const url = tls ? `https://localhost:${tls.port}` : `http://127.0.0.1:${port}`;
const ca = authority ? [authority.ca] : [];

/** いまのメモリ（MB）。Mac では、ほかと共有しているものと、捨ててよいものを除いた量 */
const memory = (pid: number): number => {
  if (!mac) return Number(/VmRSS:\s+(\d+)/.exec(readFileSync(`/proc/${pid}/status`, 'utf8'))![1]) / 1024;
  const [, n, unit] = /Footprint:\s+([\d.]+) (KB|MB)/.exec(execFileSync('footprint', [String(pid)], { encoding: 'utf8' }))!;
  return unit === 'KB' ? Number(n) / 1024 : Number(n);
};
const all: { name: string; max: number }[] = [];
/** 1つの場面を、別のプロセスでして、終わるまでの最大のメモリを出す */
async function scene<T>(name: string, device: string, work: (p: Program) => Promise<[T, string]>): Promise<T> {
  const p = await Program.start(join(dir, device), url, mac ? ['/usr/bin/time', '-l'] : [], ca);
  let told = '';
  p.child.stderr?.on('data', (b) => (told += b));
  const from = performance.now();
  const [out, note] = await work(p);
  const seconds = (performance.now() - from) / 1000;
  const max = mac ? null : Number(/VmHWM:\s+(\d+)/.exec(readFileSync(`/proc/${p.child.pid}/status`, 'utf8'))![1]) / 1024;
  await p.end();
  const peak = max ?? Number(/(\d+)\s+peak memory footprint/.exec(told)![1]) / MB;
  all.push({ name, max: peak });
  console.log(`${name}：最大 ${peak.toFixed(1)} MB、${seconds.toFixed(1)} 秒${note && `、${note}`}`);
  return out;
}
const ok = async (p: Program, ...words: (string | number)[]): Promise<void> => assert.equal(await p.ask(...words), 'ok', words[0] as string);
const speed = (from: number, bytes = size): string => `${(bytes / 1e6 / ((performance.now() - from) / 1000)).toFixed(0)} MB/秒`;
const make = async (name: string, bytes: number): Promise<{ path: string; hash: string }> => {
  const [path, hash] = [join(dir, name), createHash('sha256')];
  const out = createWriteStream(path);
  const block = randomBytes(MB);
  for (let n = 0; n * MB < bytes; n++) {
    block.writeUInt32LE(n);
    const chunk = Buffer.from(block.subarray(0, bytes - n * MB));
    hash.update(chunk);
    if (!out.write(chunk)) await once(out, 'drain');
  }
  await new Promise<void>((done) => out.end(done));
  return { path, hash: hash.digest('hex') };
};
const hashOf = async (path: string): Promise<string> => {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(path)) hash.update(chunk as Buffer);
  return hash.digest('hex');
};

try {
  const none = await Program.start('-', url, [], ca);
  await new Promise((done) => setTimeout(done, 500));
  const base = memory(none.child.pid!);
  await none.end();

  for (const name of ['one', 'two']) {
    const p = await Program.start(join(dir, name), url, [], ca);
    await ok(p, 'register', cli(db, 'code', person));
    await ok(p, 'sync');
    await p.end();
  }
  // 何も書いていないときの控え。最後に、これに戻す
  const backup = join(dir, 'backup');
  mkdirSync(backup);
  assert.equal((JSON.parse(cli(db, 'backup', backup, '--new')) as { ok: boolean }).ok, true);

  const g = await scene(`${items} 件を書いて、送る`, 'one', async (p) => {
    const g = await p.ask('group');
    await ok(p, 'many', g, items, 300);
    await ok(p, 'sync');
    assert.equal(await p.ask('pending'), '0');
    return [g, ''];
  });
  await scene(`${items} 件を、はじめから受け取る`, 'two', async (p) => {
    await ok(p, 'sync');
    assert.match(await p.ask('items', g), new RegExp(`^${items} `));
    return [null, ''];
  });
  const big = await make('big', size);
  const id = await scene(`${values.gb}GB のファイルを足す`, 'one', async (p) => {
    const from = performance.now();
    return [await p.ask('attach', g, 'big', big.path), speed(from)];
  });
  await scene(`${values.gb}GB のファイルを送る`, 'one', async (p) => {
    const from = performance.now();
    await ok(p, 'send');
    return [null, speed(from)];
  });
  const to = join(dir, 'got');
  mkdirSync(to);
  await scene(`${values.gb}GB のファイルを受け取る`, 'two', async (p) => {
    await ok(p, 'sync');
    const from = performance.now();
    assert.equal(await p.ask('open', g, to, id), String(size));
    return [null, speed(from)];
  });
  assert.equal(await hashOf(join(to, id)), big.hash);
  rmSync(join(to, id));
  // 写しを増やさないやりとり。フォルダの使っている量も見る
  process.env['EISCLOUD_KEEP'] = 'no';
  const used = (...names: string[]) => Number(execFileSync('du', ['-sk', ...names.map((n) => join(dir, n))], { encoding: 'utf8' }).split('\n').reduce((sum, l) => sum + Number(l.split('\t')[0]), 0)) / 1024;
  const placed = await scene(`${values.gb}GB の置いてあるファイルを渡す`, 'three', async (p) => {
    await ok(p, 'register', cli(db, 'code', person));
    await ok(p, 'sync');
    const path = join(await p.ask('staging'), 'copy');
    renameSync(big.path, path);
    const before = used('three');
    const from = performance.now();
    const [id] = (await p.ask('place', g, 'placed', path)).split(' ');
    return [id!, `${speed(from)}、使う量は ${before.toFixed(0)} MB から ${used('three').toFixed(0)} MB`];
  });
  await scene(`${values.gb}GB の渡したファイルを送る`, 'three', async (p) => {
    const from = performance.now();
    await ok(p, 'send');
    return [null, `${speed(from)}、使う量は ${used('three').toFixed(0)} MB`];
  });
  const saved = join(dir, 'saved');
  await scene(`${values.gb}GB のファイルを、指定した場所に受け取る`, 'three', async (p) => {
    const from = performance.now();
    await p.ask('save', g, placed, saved);
    return [null, `${speed(from)}、使う量は、その場所のほかに ${used('three').toFixed(0)} MB`];
  });
  await scene('もう受け取り終えた場所を、もう一度頼む', 'three', async (p) => {
    const from = performance.now();
    await p.ask('save', g, placed, saved);
    return [null, speed(from)];
  });
  assert.equal(await hashOf(saved), big.hash);
  rmSync(saved);
  delete process.env['EISCLOUD_KEEP'];
  const six = await scene('6つのファイルを足して、送る', 'one', async (p) => {
    const ids: string[] = [];
    for (let i = 0; i < 6; i++) ids.push(await p.ask('attach', g, `s${i}`, (await make(`s${i}`, size / 16)).path));
    await ok(p, 'send');
    return [ids, ''];
  });
  await scene('6つのファイルを、同時に受け取る', 'two', async (p) => {
    await ok(p, 'sync');
    const from = performance.now();
    assert.equal(await p.ask('open', g, to, ...six), String((size / 16) * 6));
    return [null, speed(from, (size / 16) * 6)];
  });

  const idle = await Program.start(join(dir, 'two'), url, [], ca);
  await ok(idle, 'run', 1000);
  await new Promise((done) => setTimeout(done, 6000));
  const now = memory(idle.child.pid!);
  await idle.end();
  console.log(`${items} 件の記録を開き、1秒ごとに同期しながら、何もない間：${now.toFixed(1)} MB（記録を開かないときは ${base.toFixed(1)} MB）`);

  await kill(child, 'SIGTERM');
  mkdirSync(join(dir, 'other'));
  const other = join(dir, 'other', 'x.db');
  cli(other, 'restore', backup);
  ({ child } = await serve(other, port));
  await scene(`サーバーが、何も書いていないときの控えに戻ったので、${items} 件を送り直す`, 'one', async (p) => {
    await ok(p, 'sync');
    assert.equal(await p.ask('pending'), '0');
    assert.equal(await p.ask('items', g), `${items + 8} ${items * 302 + 8 * 6}`);
    return [null, ''];
  });
  const most = Math.max(...all.map((s) => s.max));
  console.log(`増える分：何もない間 ${(now - base).toFixed(1)} MB（目標 5 MB）、最大 ${(most - base).toFixed(1)} MB（目標 20 MB）`);
} finally {
  tls?.close();
  await kill(child, 'SIGKILL');
  if (existsSync(dir)) rmSync(dir, { recursive: true });
}

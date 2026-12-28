import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { chmodSync, mkdirSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import type { Op } from '../src/shared/protocol.ts';
import { LIMITS } from '../src/shared/protocol.ts';
import { Device, World } from './harness.ts';
import { RustStore } from './rust-client.ts';
import { TESTKIT } from './testkit.ts';

// Rust 版の端末（client/）だけの試験。両方の版で同じことは、EISCLOUD_CLIENT=rust で、ほかの試験を回して見る

const code = (c: string) => ({ code: c });
/** 記録をディスクに置く端末 */
async function onDisk(w: World, person: string, dir = w.file()): Promise<{ d: Device; store: RustStore; dir: string }> {
  const store = new RustStore(dir);
  return { d: await w.device(person, { store }), store, dir };
}
/** アプリを終えて、ディスクに残ったものから始め直す */
async function restart(d: Device, dir: string): Promise<{ d: Device; store: RustStore }> {
  d.cloud.close();
  d.store.close();
  const store = new RustStore(dir);
  const next = new Device(d.world, d.person, { store });
  await next.reopen();
  return { d: next, store };
}
const bytes = (dir: string) => readdirSync(dir).sort().map((name) => [name, readFileSync(join(dir, name)).toString('latin1')] as const);

test('もっと新しいアプリが作った記録は、断って、何も変えない', async () => {
  const w = new World();
  const { d, dir } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  await d.put(g, 'x', 'まだ送っていない');
  d.cloud.close();
  d.store.close();
  const version = (n: number) => {
    const db = new DatabaseSync(join(dir, 'cloud.db'));
    db.exec(`PRAGMA user_version = ${n}`);
    db.close();
  };
  version(2);
  const before = bytes(dir);
  assert.throws(() => new RustStore(dir), code('newer_store'));
  assert.deepEqual(bytes(dir), before);
  version(1);
  const again = await restart(d, dir);
  assert.deepEqual(await again.d.view(), { [`${g}/x`]: 'まだ送っていない' });
  await again.d.sync();
  assert.equal(await again.d.cloud.pendingCount(), 0);
  w.end();
});

test('記録は、本人だけが読める。前からあるフォルダでも、SQLite が横に作るファイルでも', async () => {
  const w = new World();
  const dir = w.file();
  mkdirSync(dir);
  chmodSync(dir, 0o755);
  const { d } = await onDisk(w, w.person('one'), dir);
  await d.create('notes', 'private');
  const modes = Object.fromEntries(['', ...readdirSync(dir)].map((name) => [name, (statSync(join(dir, name)).mode & 0o777).toString(8)]));
  assert.deepEqual(modes, { '': '700', 'cloud.db': '600', 'cloud.db-wal': '600', 'cloud.db-shm': '600' });
  w.end();
});

test('全部消すと、中身も登録の鍵も、ディスクに残らない', async () => {
  const w = new World();
  const { d, dir } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  await d.put(g, 'x', 'SECRET-1');
  await d.sync();
  await d.put(g, 'y', 'SECRET-2');
  const has = (text: string) => bytes(dir).some(([, body]) => body.includes(text));
  assert.ok(has('SECRET-1') && has('SECRET-2') && has(d.key!));
  await d.cloud.forget();
  assert.deepEqual([has('SECRET'), has(d.key!)], [false, false]);
  w.end();
});

test('置き場が足りなくなっても、送信待ちも、前の記録もなくならない。空けば続けられる', async () => {
  const w = new World();
  const { d, store, dir } = await onDisk(w, w.person('one'));
  const mac = await w.device(d.person);
  const g = await d.create('notes', 'private');
  await d.put(g, 'old', 'old');
  for (const x of [d, mac]) await x.sync();
  // いまの大きさから、あまり増やせないようにする
  const limit = () => {
    const pages = Number(new DatabaseSync(join(dir, 'cloud.db'), { readOnly: true }).prepare('PRAGMA page_count').get()!['page_count']);
    assert.ok(store.sql(`PRAGMA max_page_count = ${pages + 20}`));
  };
  limit();
  const kept: Record<string, string> = { [`${g}/old`]: 'old' };
  let refused = 0;
  for (let i = 0; i < 40; i++) {
    const text = `${i}`.padEnd(10_000, '.');
    await d.put(g, `i${i}`, text).then(() => (kept[`${g}/i${i}`] = text), (e: { code: string }) => {
      assert.equal(e.code, 'local');
      refused++;
    });
  }
  assert.ok(refused > 0 && refused < 40, `${refused}`);
  const waiting = await d.cloud.pendingCount();
  assert.equal(waiting, 40 - refused);
  assert.deepEqual(await d.view(), Object.fromEntries(Object.entries(kept).sort(([a], [b]) => (a < b ? -1 : 1))));
  // ほかの端末からの分が入らない。印は進まず、送信待ちもそのまま
  for (let i = 0; i < 40; i++) await mac.put(g, `m${i}`, 'm'.padEnd(20_000, '.'));
  await mac.sync();
  assert.equal(await d.cloud.sync(), 'error');
  assert.equal(await d.cloud.pendingCount(), waiting);
  for (const [k, v] of Object.entries(kept)) assert.equal((await d.view())[k], v);
  // 開き直しても同じ。空けば、全部送れて、全部届く
  const again = await restart(d, dir);
  assert.equal(await again.d.cloud.pendingCount(), waiting);
  for (const x of [again.d, mac]) await x.sync();
  assert.equal(Object.keys(await again.d.view()).length, 1 + waiting + 40);
  assert.deepEqual(await again.d.view(), await mac.view());
  w.end();
});

test('書いている最中に強制終了しても、書けたと返した分は全部あり、まとめて書いた分は全部あるか全部ないか', async () => {
  const w = new World();
  const dir = w.file();
  let last = -1;
  for (const ms of [0, 5, 20, 40]) {
    const child = spawn(join(TESTKIT, '../eiscloud-writes'), [dir, '1000000'], { stdio: ['ignore', 'pipe', 'inherit'] });
    let out = '';
    const ended = new Promise((done) => child.on('close', done));
    await new Promise<void>((done) => child.stdout.on('data', (b: Buffer) => { out += b.toString(); done(); }));
    await new Promise((done) => setTimeout(done, ms));
    child.kill('SIGKILL');
    await ended;
    const said = out.split('\n').slice(0, -1).map(Number);
    last = said.at(-1)!;
    const store = new RustStore(dir);
    const ops = store.rows('outbox').map((r) => r['op'] as Op).filter((op) => op.kind === 'put');
    store.close();
    const ids = new Set(ops.map((op) => op.id));
    assert.equal(ids.size, ops.length);
    for (const n of said) assert.ok(ids.has(`a${n}`), `${n}`);
    for (const id of ids) assert.ok(ids.has((id.startsWith('a') ? 'b' : 'a') + id.slice(1)), id);
  }
  assert.ok(last > 3, `${last}`);
  w.end();
});

test('送って、返事の前に落ちても、1回分になる。落ちたあとに書き直した分も入る', async () => {
  const w = new World();
  const person = w.person('one');
  const { d, dir } = await onDisk(w, person);
  const g = await d.create('notes', 'private');
  await d.put(g, 'x', 'first');
  d.afterReply = async () => d.cloud.close(); // サーバーには入った
  void d.cloud.sync();
  await new Promise((done) => setTimeout(done));
  const { d: next } = await restart(d, dir);
  assert.equal(await next.cloud.pendingCount(), 2);
  await next.put(g, 'x', 'second');
  await next.sync();
  const { versions } = await next.cloud.history(g, 'x');
  assert.deepEqual([(await next.view())[`${g}/x`], versions.map((v) => v.data)], ['second', ['first']]);
  w.end();
});

test('返事を記録する途中で失敗したら、前の印と送信待ちのまま。もう一度送れば、1回分になる', async () => {
  const w = new World();
  const { d, store } = await onDisk(w, w.person('one'));
  const mac = await w.device(d.person);
  const g = await d.create('notes', 'private');
  await d.put(g, 'x', 'mine');
  await d.sync();
  await mac.sync();
  await mac.put(g, 'y', 'theirs');
  await mac.sync();
  await d.put(g, 'x', 'mine 2');
  const tables = () => (['meta', 'groups', 'items', 'outbox', 'held'] as const).map((t) => store.rows(t).map((r) => ({ ...r, tried: true })));
  const before = tables();
  // 返事の記録のはじめ、間、終わり
  for (const at of ['DELETE ON outbox', 'INSERT ON items', "INSERT ON meta WHEN new.k = 'token'"]) {
    assert.ok(store.sql(`CREATE TEMP TRIGGER stop BEFORE ${at} BEGIN SELECT RAISE(ABORT, ''); END`));
    assert.equal(await d.cloud.sync(), 'error', at);
    assert.deepEqual(tables(), before, at);
    assert.ok(store.sql('DROP TRIGGER stop'));
  }
  for (const x of [d, mac]) await x.sync();
  for (const x of [d, mac]) assert.deepEqual(await x.view(), { [`${g}/x`]: 'mine 2', [`${g}/y`]: 'theirs' });
  assert.deepEqual((await d.cloud.history(g, 'x')).versions.map((v) => v.data), ['mine']);
  w.end();
});

test('サーバーが控えに戻ったあとの送り直しは、どの1往復の前後で落ちても、開き直せば全部戻る', async () => {
  let ended = false;
  for (let stop = 1; !ended; stop++) for (const lost of [true, false]) {
    const w = new World();
    const { d, dir } = await onDisk(w, w.person('one'));
    const other = await w.device(w.person('two'));
    const g = await d.create('notes', 'family');
    await d.put(g, 'x', 'old');
    await d.sync();
    const saved = w.backup();
    // 送り直しが何回にも分かれる数
    await d.cloud.write((t) => { for (let i = 0; i < 2 * LIMITS.opsPerRequest; i++) t.put(g, `i${i}`, i); });
    await d.put(g, 'x', 'new');
    await d.sync();
    await d.put(g, 'waiting', 'waiting');
    const all = await d.view();
    w.restore(saved);
    let calls = 0;
    const at = () => ++calls === stop;
    if (lost) d.onArrive = async () => { if (at()) { d.cloud.close(); throw new Error('落ちた'); } return () => undefined; };
    else d.afterReply = async () => { if (at()) d.cloud.close(); };
    const done = d.cloud.sync();
    await Promise.race([done, new Promise((ok) => setTimeout(ok, 50))]);
    ended = calls < stop;
    if (stop === 1) assert.ok(!ended);
    const { d: next } = await restart(d, dir);
    assert.deepEqual(await next.view(), all, `${stop}`); // つなぐ前から、手元には全部ある
    for (const x of [next, other]) await x.sync();
    for (const x of [next, other]) assert.deepEqual(await x.view(), all, `${stop}`);
    assert.deepEqual([await next.cloud.pendingCount(), await next.cloud.held()], [0, []]);
    w.end();
  }
});

test('件がとても多くても書けて、版の一覧に入らないまとまりは断る', async () => {
  const w = new World();
  const { d } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  await d.cloud.write((t) => { for (let i = 0; i < LIMITS.shown; i++) t.put(g, `i${i}`, i); });
  await d.share(g, 'family'); // ちょうど上限
  await d.share(g, 'private');
  await d.put(g, 'one-more', 1);
  await assert.rejects(d.share(g, 'family'), code('too_large'));
  w.end();
});

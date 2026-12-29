import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { appendFileSync, chmodSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { after, test } from 'node:test';
import type { Op } from '../src/shared/protocol.ts';
import { LIMITS } from '../src/shared/protocol.ts';
import { DAY, Device, World } from './harness.ts';
import { type RustCloud, RustStore } from './rust-client.ts';
import { TESTKIT } from './testkit.ts';

// SQLite が一時ファイルを作る所。試験用のプロセスは、はじめて頼んだときに、この設定で始まる
const TEMP = mkdtempSync(join(tmpdir(), 'eiscloud-temp-'));
process.env['SQLITE_TMPDIR'] = TEMP;
after(() => rmSync(TEMP, { recursive: true }));

// Rust 版の端末（client/）だけの試験。両方の版で同じことは、EISCLOUD_CLIENT=rust で、ほかの試験を回して見る

const code = (c: string) => ({ code: c });
/** 記録をディスクに置く端末 */
async function onDisk(w: World, person: string, dir = w.file()): Promise<{ d: Device; store: RustStore; dir: string }> {
  const store = new RustStore({ dir });
  return { d: await w.device(person, { store }), store, dir };
}
/** アプリを終えて、ディスクに残ったものから始め直す */
async function restart(d: Device, dir: string): Promise<{ d: Device; store: RustStore }> {
  d.cloud.close();
  d.store.close();
  const store = new RustStore({ dir });
  const next = new Device(d.world, d.person, { store });
  await next.reopen();
  return { d: next, store };
}
/** 書かせ続け、何か出してから ms ミリ秒後に、強制終了する。出したものを返す */
async function killed(args: string[], ms: number): Promise<string> {
  const child = spawn(join(TESTKIT, '../eiscloud-writes'), args, { stdio: ['ignore', 'pipe', 'inherit'] });
  let out = '';
  const ended = new Promise((done) => child.on('close', (...how) => done(how.join(' '))));
  const began = new Promise<string>((done) => child.stdout.on('data', (b: Buffer) => { out += b.toString(); done('出た'); }));
  assert.equal(await Promise.race([began, ended]), '出た', '何も出さずに終わった');
  await new Promise((done) => setTimeout(done, ms));
  child.kill('SIGKILL');
  await ended;
  return out;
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
  version(3);
  const before = bytes(dir);
  assert.throws(() => new RustStore({ dir }), code('newer_store'));
  assert.deepEqual(bytes(dir), before);
  version(2);
  const again = await restart(d, dir);
  assert.deepEqual(await again.d.view(), { [`${g}/x`]: 'まだ送っていない' });
  await again.d.sync();
  assert.equal(await again.d.cloud.pendingCount(), 0);
  w.end();
});

test('前の形の記録は、足りない表を足して開く', async () => {
  const w = new World();
  const { d, dir } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  await d.put(g, 'x', 'まだ送っていない');
  await d.cloud.addFile(g, new Blob(['file']));
  d.cloud.close();
  d.store.close();
  const db = new DatabaseSync(join(dir, 'cloud.db'));
  db.exec('DROP TABLE saving; ALTER TABLE files DROP COLUMN given; ALTER TABLE files DROP COLUMN unseen; PRAGMA user_version = 1');
  db.close();
  const again = await restart(d, dir);
  assert.deepEqual(await again.d.view(), { [`${g}/x`]: 'まだ送っていない' });
  const after = new DatabaseSync(join(dir, 'cloud.db'), { readOnly: true });
  assert.deepEqual(after.prepare('SELECT temp FROM saving').all(), []);
  assert.deepEqual(after.prepare('SELECT given, unseen FROM files').all().map((r) => ({ ...r })), [{ given: 0, unseen: null }]);
  after.close();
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
  assert.deepEqual(modes, { '': '700', 'cloud.db': '600', 'cloud.db-wal': '600', 'cloud.db-shm': '600', 'cloud.spare': '600' });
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

test('全部消すときに、別の接続が読んでいたら「消し切れていない」と返し、読み終わったあとで消す', async () => {
  for (const next of ['もう一度頼む', '同期する', '登録する', '開き直す']) {
    const w = new World();
    const { d, store, dir } = await onDisk(w, w.person('one'));
    const cloud = d.cloud as unknown as RustCloud;
    const g = await d.create('notes', 'private');
    await d.sync();
    await d.put(g, 'x', 'SECRET');
    const key = d.key!;
    const left = () => bytes(dir).some(([, body]) => body.includes('SECRET') || body.includes(key));
    // このプロセスでは開かない。中身を見るためにファイルを読んで閉じると、その接続のロックも外れる
    const reader = new RustStore({ dir });
    assert.ok(reader.sql('BEGIN; SELECT * FROM meta'));
    await d.cloud.forget();
    assert.deepEqual([cloud.erased, left(), await d.view(), await d.cloud.pendingCount()], [false, true, {}, 0], next);
    // 読んでいる間は、同期しても登録しても、待たせずに続く
    const from = Date.now();
    assert.equal(await d.cloud.sync(), 'unregistered');
    assert.deepEqual([left(), Date.now() - from < 1000], [true, true]);
    assert.ok(reader.sql('COMMIT'));
    if (next === '開き直す') {
      const again = new RustStore({ dir });
      assert.ok(!left(), next);
      again.close();
    } else if (next === 'もう一度頼む') {
      await d.cloud.forget();
      assert.ok(cloud.erased);
    } else if (next === '同期する') await d.cloud.sync();
    else await d.register();
    assert.ok(!left(), next);
    reader.close();
    store.close();
    w.end();
  }
});

test('置き場がいっぱいでも、全部消せる', async () => {
  const w = new World();
  const { d, store, dir } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  await d.sync();
  for (let i = 0; i < 40; i++) await d.put(g, `i${i}`, 'SECRET'.padEnd(100_000, '.'));
  const key = d.key!;
  d.cloud.close();
  store.close();
  // どのファイルも、これより大きくは書けない（いっぱいのときと同じく、書こうとすると失敗する）
  const run = (kb: number) => execFileSync('bash', ['-c', `trap '' XFSZ; ulimit -f ${kb}; exec "$0" "$1" forget`, join(TESTKIT, '../eiscloud-writes'), dir]).toString();
  assert.equal(run(1000).trim(), 'All');
  for (const [name, body] of bytes(dir)) assert.ok(!body.includes('SECRET') && !body.includes(key), name);
  const again = new RustStore({ dir });
  assert.deepEqual([...again.rows('meta'), ...again.rows('outbox')], []);
  again.close();
  w.end();
});

test('ディスクが本当にいっぱいでも、いっぱいになり方によらず、全部消せて、登録し直せる', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'eiscloud-full-'));
  const writes = join(TESTKIT, '../eiscloud-writes');
  const run = (cmd: string, ...args: string[]) => execFileSync(cmd, args, { stdio: ['ignore', 'pipe', 'pipe'] }).toString();
  let out: string;
  try {
    if (process.platform === 'darwin') {
      const disk = run('hdiutil', 'attach', '-nomount', 'ram://40960').trim();
      try {
        run('newfs_hfs', disk);
        run('mount', '-t', 'hfs', '-o', 'nobrowse', disk, dir);
        try {
          out = run(writes, dir, 'full');
        } finally {
          run('umount', dir);
        }
      } finally {
        run('hdiutil', 'detach', disk);
      }
    } else {
      // このプロセスだけに見えるディスク。終われば消える
      const own = process.env['CI'] ? ['sudo', '-n', 'unshare', '-m'] : ['unshare', '-Urm'];
      const mount = (then: string) => run('env', ...own, 'bash', '-c', `mount -t tmpfs -o size=20m none "$1" && ${then}`, writes, dir);
      try {
        mount('true');
      } catch (e) {
        if (process.env['CI']) throw e;
        return t.skip('小さなディスクを作れない');
      }
      out = mount('exec "$0" "$1" full');
    }
  } finally {
    rmSync(dir, { recursive: true });
  }
  const lines = out.trim().split('\n');
  assert.equal(lines.length, 24);
  assert.deepEqual(lines.filter((l) => !l.endsWith('：All、書ける')), []);
});

test('別の接続が書いていて全部消せなかったら、取っておく場所は残り、書き終わったあとで消せる', async () => {
  const w = new World();
  const { d, store, dir } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  await d.put(g, 'x', 'SECRET');
  const writer = new RustStore({ dir });
  assert.ok(writer.sql('BEGIN IMMEDIATE'));
  const from = Date.now();
  await assert.rejects(d.cloud.forget());
  const waited = Date.now() - from;
  assert.equal(statSync(join(dir, 'cloud.spare')).size, 1 << 20);
  assert.ok(waited < 8000, '待つのは1度だけ');
  assert.deepEqual(await d.view(), { [`${g}/x`]: 'SECRET' });
  assert.ok(writer.sql('ROLLBACK'));
  writer.close();
  await d.cloud.forget();
  assert.ok((d.cloud as unknown as RustCloud).erased);
  for (const [name, body] of bytes(dir)) assert.ok(!body.includes('SECRET'), name);
  store.close();
  w.end();
});

test('中身をいまは読めないだけなら、まだ送っていないファイルを消さず、ほかを先に送り、読めるようになったら送る', { skip: process.getuid?.() === 0 && '管理者は、いつでも読める' }, async () => {
  const w = new World();
  const { d, store, dir } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  const ids: string[] = [];
  for (const text of ['one', 'two', 'three']) {
    ids.push(await d.cloud.addFile(g, new Blob([text])));
    await d.cloud.write((x) => x.put(g, text, text, [ids.at(-1)!]));
  }
  const bodies = () => store.rows('files').map((r) => join(dir, 'bodies', String(r['body'])));
  const first = store.rows('files').sort((a, b) => (String(a['id']) < String(b['id']) ? -1 : 1))[0]!;
  const path = join(dir, 'bodies', String(first['body']));
  chmodSync(path, 0);
  assert.equal(await d.cloud.sendFiles(), 'error');
  assert.equal(bodies().length, 3);
  assert.deepEqual(readdirSync(join(dir, 'bodies')).length, 3);
  assert.deepEqual((await d.cloud.files()).filter((f) => f.state !== 'here').map((f) => f.id), [first['id']]);
  await assert.rejects(d.cloud.openFile(g, String(first['id'])), code('local'));
  const again = await restart(d, dir);
  assert.deepEqual(readdirSync(join(dir, 'bodies')).length, 3);
  chmodSync(path, 0o600);
  assert.equal(await again.d.cloud.sendFiles(), 'ok');
  assert.deepEqual([await again.d.cloud.pendingCount(), await again.d.cloud.held()], [0, []]);
  const other = await w.device(d.person);
  await other.sync();
  const texts = await Promise.all(ids.map(async (id) => (await other.cloud.openFile(g, id)).text()));
  assert.deepEqual(texts, ['one', 'two', 'three']);
  again.store.close();
  w.end();
});

test('置き場に消せないものがあっても、足すのも、受け取るのも続ける。全部消したとは言わない', async () => {
  const w = new World();
  const { d, store, dir } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  mkdirSync(join(dir, 'bodies', '0'.repeat(32)), { recursive: true });
  const id = await d.cloud.addFile(g, new Blob(['text']));
  await d.cloud.write((x) => x.put(g, 'x', 1, [id]));
  await assert.rejects(d.cloud.addFile('f'.repeat(32), new Blob(['x'])), code('not_found'));
  assert.equal(await d.cloud.sendFiles(), 'ok');
  // 中身がなくなっていたら、受け取り直す
  rmSync(join(dir, 'bodies', String(store.rows('files')[0]!['body'])));
  assert.equal(await (await d.cloud.openFile(g, id)).text(), 'text');
  assert.equal(await (await d.cloud.openFile(g, id)).text(), 'text');
  await d.cloud.forget();
  assert.equal((d.cloud as unknown as RustCloud).erased, false);
  assert.deepEqual(readdirSync(join(dir, 'bodies')), ['0'.repeat(32)]);
  // 消せるようになってからもう一度頼めば、全部消したと言う
  rmSync(join(dir, 'bodies', '0'.repeat(32)), { recursive: true });
  await d.cloud.forget();
  assert.equal((d.cloud as unknown as RustCloud).erased, true);
  store.close();
  w.end();
});

test('置き場所の親のフォルダが、通れて書けるだけで読めなくても、はじめから開ける', { skip: process.getuid?.() === 0 && '管理者は、いつでも読める' }, async () => {
  const w = new World();
  const parent = w.file();
  mkdirSync(parent);
  chmodSync(parent, 0o311);
  try {
    const { d, store } = await onDisk(w, w.person('one'), join(parent, 'cloud'));
    const g = await d.create('notes', 'private');
    const id = await d.cloud.addFile(g, new Blob(['text']));
    await d.cloud.write((x) => x.put(g, 'x', 1, [id]));
    assert.equal(await d.cloud.sendFiles(), 'ok');
    store.close();
  } finally {
    chmodSync(parent, 0o700);
  }
  w.end();
});

test('同じプロセスで2回開いても、はじめの接続のロックは残る', async () => {
  const w = new World();
  const { d, store, dir } = await onDisk(w, w.person('one'));
  const again = new RustStore({ dir });
  // 使っている接続があれば、ほかのプロセスは、追記して書く形をやめられない
  const other = new DatabaseSync(join(dir, 'cloud.db'));
  assert.throws(() => other.exec('PRAGMA locking_mode = EXCLUSIVE; PRAGMA journal_mode = DELETE'), /locked/);
  other.close();
  again.close();
  d.cloud.close();
  store.close();
  w.end();
});

test('はじめて開くときに、ほかのプロセスが作っている最中なら、待つ', async () => {
  const w = new World();
  const dir = w.file();
  mkdirSync(dir, { mode: 0o700 });
  writeFileSync(join(dir, 'cloud.db'), '', { mode: 0o600 });
  const other = new DatabaseSync(join(dir, 'cloud.db'));
  other.exec('BEGIN IMMEDIATE');
  const child = spawn(join(TESTKIT, '../eiscloud-writes'), [dir, '1'], { stdio: ['ignore', 'pipe', 'ignore'] });
  const ended = new Promise((done) => child.on('close', done));
  await new Promise((done) => setTimeout(done, 1000));
  other.exec('ROLLBACK');
  other.close();
  assert.equal(await ended, 0);
  w.end();
});

test('結果や行のない返事は、おかしな返事として1回でやめる', async () => {
  const w = new World();
  const { d } = await onDisk(w, w.person('one'));
  await d.create('notes', 'private');
  const call = w.call.bind(w);
  for (const missing of ['results', 'rows']) {
    let calls = 0;
    w.call = (path, key, body) => {
      const res = call(path, key, body);
      // 止まらないときも、試験は終わるようにする
      if (++calls < 20) delete (res.body as Record<string, unknown>)[missing];
      return res;
    };
    assert.deepEqual([await d.cloud.sync(), calls], ['error', 1], missing);
  }
  w.call = call;
  assert.equal(await d.cloud.sync(), 'ok');
  w.end();
});

test('はじめから受け取り直すとき、印だけを書き、中身は書き直さない', async () => {
  const w = new World();
  const { d, dir, store } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  await d.sync();
  const saved = w.backup();
  for (let i = 0; i < 10; i++) await d.cloud.write((t) => { for (let j = 0; j < 20; j++) t.put(g, `i${i}-${j}`, 'x'.repeat(50_000)); });
  await d.sync();
  w.restore(saved);
  assert.ok(store.sql('PRAGMA wal_checkpoint(TRUNCATE)'));
  let most = 0;
  d.cloud.onChange(() => (most = Math.max(most, statSync(join(dir, 'cloud.db-wal')).size)));
  await d.sync();
  assert.ok(most > 0 && most < 8 << 20, `${most}`); // 中身は、全部で 10MB
  assert.equal(Object.keys(await d.view()).length, 200);
  w.end();
});

test('送信待ちが多いまま画面を読んでも、中身を一時ファイルに書かない', async () => {
  const w = new World();
  const { d } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  for (let i = 0; i < 90; i++) await d.put(g, `i${i}`, `${i}`.padEnd(100_000, '.'));
  const before = statSync(TEMP, { bigint: true }).mtimeNs;
  assert.equal(Object.keys(await d.view()).length, 90);
  assert.equal(statSync(TEMP, { bigint: true }).mtimeNs, before);
  w.end();
});

test('送れなかった分は、1つずつ読む', async () => {
  const w = new World();
  const dir = w.file();
  const store = new RustStore({ dir });
  const data = 'x'.repeat(1_000_000);
  const row = { kind: 'put', service: 'notes', group: 'g', data, scope: 'private', reason: 'scope_changed', wroteAt: 0 };
  store.load(JSON.stringify({ held: Array.from({ length: 100 }, (_, i) => ({ k: `k${i}`, id: `i${i}`, ...row })) }));
  store.close();
  const child = spawn(join(TESTKIT, '../eiscloud-writes'), [dir, 'held'], { stdio: ['pipe', 'pipe', 'inherit'] });
  const ended = new Promise((done) => child.on('close', done));
  const size = await new Promise((done) => child.stdout.once('data', (b: Buffer) => done(Number(b.toString()))));
  const rss = Number(execFileSync('ps', ['-o', 'rss=', '-p', `${child.pid}`]).toString()) / 1024;
  child.stdin.end();
  assert.deepEqual([size, await ended], [100 * 1_000_002, 0]);
  assert.ok(rss < 40, `${rss}MB`);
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
    const out = await killed([dir, '1000000'], ms);
    const said = out.split('\n').slice(0, -1).map(Number);
    last = said.at(-1)!;
    const store = new RustStore({ dir });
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

// ---- ファイル ----

/** ファイルを1つ使う件を書く */
async function attach(d: Device, group: string, id: string, text: string): Promise<string> {
  const file = await d.cloud.addFile(group, new Blob([text]));
  await d.cloud.write((t) => t.put(group, id, id, [file]));
  return file;
}
async function all<T>(list: AsyncIterable<T>): Promise<T[]> {
  const out: T[] = [];
  for await (const x of list) out.push(x);
  return out;
}
const open = async (d: Device, group: string, id: string) => (await d.cloud.openFile(group, id)).text();
/** 1台が足して送った、いくつかのファイル */
async function shared(w: World, texts: string[]): Promise<{ person: string; g: string; ids: string[] }> {
  const person = w.person('one');
  const phone = await w.device(person);
  const g = await phone.create('notes', 'private');
  const ids: string[] = [];
  for (const [i, text] of texts.entries()) ids.push(await attach(phone, g, `i${i}`, text));
  assert.equal(await phone.cloud.sendFiles(), 'ok');
  return { person, g, ids };
}

test('ファイルを足している最中に強制終了しても、ID を返した分は中身が全部ある。書きかけは、7日で消える', async () => {
  const w = new World();
  const dir = w.file();
  const size = 3_000_000;
  let half = 0;
  const rounds: string[] = [];
  // 足し終えてから次を始めるまでの間に終わることもある。足している途中で終わった回が出るまで、続ける
  for (let round = 0; round < 5 || (half === 0 && round < 100); round++) {
    const ms = [0, 3, 10, 25, 40][round % 5]!;
    const said = (await killed([dir, '1000000', String(size)], ms)).split('\n').slice(0, -1).map((line) => line.split(' ') as [string, string]);
    const store = new RustStore({ dir });
    const rows = new Map(store.rows('files').map((r) => [r['id'], r]));
    for (const [id, letter] of said) {
      const row = rows.get(id);
      assert.deepEqual([row?.['state'], row?.['size']], ['unsent', size], `${ms} ミリ秒、${id}`);
      const body = readFileSync(join(dir, 'bodies', String(row!['body'])));
      assert.ok(body.length === size && body.every((b) => b === letter.charCodeAt(0)), `${ms} ミリ秒、${id}：${body.length} バイト`);
    }
    const states = [...rows.values()].map((r) => r['state']);
    half += states.filter((s) => s === 'adding').length;
    rounds.push(`${ms} ミリ秒：返したもの ${said.length}、記録 ${states.slice(-3).join('、')}（全部で ${states.length}）、中身 ${readdirSync(join(dir, 'bodies')).length}`);
    store.close();
  }
  assert.ok(half > 0, `どれも、足している途中ではなかった\n${rounds.join('\n')}`);
  // 書く件がないまま 7 日たつと、足し終えた分も消える
  const store = new RustStore({ dir });
  const d = new Device(w, 'x', { store });
  const at = Math.max(...store.rows('files').map((r) => Number(r['at'])));
  w.now = at + 7 * DAY - 1000;
  await d.reopen();
  assert.ok(store.rows('files').length > 0, '7日たつ前に消えた');
  w.now = at + 7 * DAY;
  await d.reopen();
  assert.deepEqual([store.rows('files'), readdirSync(join(dir, 'bodies'))], [[], []]);
  d.cloud.close();
  store.close();
  w.end();
});

test('受け取っている途中で落ちたら、続きから受け取る。書き切っていない終わりは捨てる', async () => {
  const w = new World();
  const text = '0123456789'.repeat(5); // 8 バイトずつ、7つの部分
  const { person, g, ids: [id] } = await shared(w, [text]);
  const { d, dir } = await onDisk(w, person);
  await d.sync();
  const receive = d.files.receive;
  d.files.receive = async (...args) => {
    const { status, body } = await receive(...args);
    return { status, body: (async function* () {
      yield* (await all(body!)).slice(0, 1); // 半分だけ届いて、落ちる
      d.cloud.close();
    })() };
  };
  void open(d, g, id!);
  await new Promise((done) => setTimeout(done, 20));
  d.store.close();
  const [name] = readdirSync(join(dir, 'bodies'));
  appendFileSync(join(dir, 'bodies', name!), 'ごみ');
  const store = new RustStore({ dir });
  const next = new Device(w, person, { store });
  await next.reopen();
  assert.deepEqual(await next.cloud.files(), []); // 受け取りかけは、画面に出さない
  const from: number[] = [];
  const again = next.files.receive;
  next.files.receive = (key, file, at, signal) => (from.push(at), again(key, file, at, signal));
  assert.equal(await open(next, g, id!), text);
  assert.deepEqual(from, [24]); // 25 バイト届いていて、終わった部分は3つ
  next.offline = true;
  assert.equal(await open(next, g, id!), text);
  w.end();
});

test('記録を消して、中身を消す前に落ちても、次に開いたときに消える', async () => {
  const w = new World();
  const { d, store, dir } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  const id = await attach(d, g, 'x', '残す');
  writeFileSync(join(dir, 'bodies', 'f'.repeat(32)), 'どこからも指されていない');
  store.sql(`INSERT INTO hashes VALUES ('${'f'.repeat(32)}', 0, 'x')`);
  const { d: next, store: after } = await restart(d, dir);
  assert.deepEqual(readdirSync(join(dir, 'bodies')).length, 1);
  assert.deepEqual(after.sql("INSERT INTO hashes VALUES ('" + 'f'.repeat(32) + "', 0, 'x')"), true); // 前の行も消えている
  assert.equal(await open(next, g, id), '残す');
  const modes = ['bodies', join('bodies', readdirSync(join(dir, 'bodies'))[0]!)].map((x) => (statSync(join(dir, x)).mode & 0o777).toString(8));
  assert.deepEqual(modes, ['700', '600']);
  w.end();
});

test('置き場が足りない端末で、いくつも同時に開いても、どれも開ける', async () => {
  const w = new World();
  const texts = ['a', 'b', 'c', 'd'].map((x) => x.repeat(60));
  const { person, g, ids } = await shared(w, texts);
  const d = await w.device(person, { store: new RustStore({ limit: 100 }) });
  await d.sync();
  for (let i = 0; i < 5; i++) assert.deepEqual(await Promise.all(ids.map((id) => open(d, g, id))), texts);
  const kept = await Promise.all((await d.store.bodies.keys()).map(async (k) => (await d.store.bodies.get(k))!.size));
  assert.ok(kept.reduce((a, b) => a + b, 0) <= 100);
  d.cloud.close();
  d.store.close();
  w.end();
});

test('同じファイルを2か所で開いて、先に開いたほうがやめても、もう片方は開ける。届いた分は受け取り直さない', async () => {
  const w = new World();
  const text = '0123456789'.repeat(5);
  const { person, g, ids: [id] } = await shared(w, [text]);
  const d = await w.device(person, { store: new RustStore() });
  await d.sync();
  const from: number[] = [];
  const receive = d.files.receive;
  const wait = Promise.withResolvers<void>();
  d.files.receive = async (key, file, at, signal) => {
    from.push(at);
    const { status, body } = await receive(key, file, at, signal);
    if (from.length > 1) return { status, body };
    return { status, body: (async function* () {
      yield* (await all(body!)).slice(0, 1);
      await wait.promise; // ここで止まっている
    })() };
  };
  const stop = new AbortController();
  const first = d.cloud.openFile(g, id!, { signal: stop.signal });
  const second = open(d, g, id!);
  await new Promise((done) => setTimeout(done, 20));
  stop.abort();
  await assert.rejects(first, code('offline'));
  assert.equal(await second, text);
  assert.deepEqual(from, [0, 24]);
  wait.resolve();
  d.cloud.close();
  d.store.close();
  w.end();
});

test('ファイルを預けた直後に止まり、使う件を送っていなくても、次の sendFiles で送る', async () => {
  const w = new World();
  const { d, dir } = await onDisk(w, w.person('one'));
  const g = await d.create('notes', 'private');
  const id = await attach(d, g, 'x', '中身');
  await d.sync();
  d.afterReply = async () => {
    if (w.app.db.get('SELECT 1 FROM files WHERE done = 1')) d.cloud.close(); // finish に 200 が返ったところ
  };
  void d.cloud.sendFiles();
  await new Promise((done) => setTimeout(done, 20));
  const { d: next, store } = await restart(d, dir);
  assert.deepEqual([await next.cloud.pendingCount(), store.rows('files').map((f) => f['state'])], [1, ['unsent']]);
  w.now += 16_000; // 落ちた端末が持っていた、送る役の期限が切れるまで
  assert.equal(await next.cloud.sendFiles(), 'ok');
  assert.equal(await next.cloud.pendingCount(), 0);
  // 預かったと記録したあと、同期の前に止まった場合。送るファイルは、もうない
  const second = await attach(next, g, 'y', '中身2');
  next.onArrive = async (path) => {
    if (path === '/v1/sync') next.cloud.close();
    return () => undefined;
  };
  void next.cloud.sendFiles();
  await new Promise((done) => setTimeout(done, 20));
  const { d: last, store: after } = await restart(next, dir);
  assert.deepEqual([await last.cloud.pendingCount(), after.rows('files').map((f) => f['state'])], [1, ['here', 'here']]);
  w.now += 16_000;
  assert.equal(await last.cloud.sendFiles(), 'ok');
  assert.equal(await last.cloud.pendingCount(), 0);
  const mac = await w.device(d.person);
  await mac.sync();
  assert.deepEqual([await open(mac, g, id), await open(mac, g, second)], ['中身', '中身2']);
  w.end();
});

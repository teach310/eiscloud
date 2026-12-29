import assert from 'node:assert/strict';
import { type ChildProcess, execFileSync, spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { after, test } from 'node:test';
import { Cloud } from '../src/client/index.ts';
import { MemoryStore } from '../src/client/store.ts';
import { BIN, KEY_FILE, children, cli, kill, serve, side } from './process.ts';
import type { BackupReport } from './testkit.ts';

// 控えの下位コマンドを、本番の実行ファイルで動かす。中の決まりは test/backup.test.ts で見る
const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
after(() => {
  for (const c of children) c.kill('SIGKILL');
  rmSync(dir, { recursive: true, force: true });
});
const env = (db: string, more: object = {}): NodeJS.ProcessEnv => ({ ...process.env, EISCLOUD_DB: db, EISCLOUD_FREE_GB: '0', ...more });
const wait = (ms: number) => new Promise<void>((done) => setTimeout(done, ms));
/** 1回だけ起動して、控えられる形にする */
const begin = async (db: string): Promise<void> => {
  const s = await serve(db);
  await kill(s.child, 'SIGTERM');
};
interface Ended { code: number | null; out: string; err: string }
function start(db: string, args: string[], more: object = {}): { child: ChildProcess; ended: Promise<Ended> } {
  const child = spawn(BIN, args, { env: env(db, more), stdio: ['ignore', 'pipe', 'pipe'] });
  let [out, err] = ['', ''];
  child.stdout.on('data', (d) => (out += d));
  child.stderr.on('data', (d) => (err += d));
  return { child, ended: new Promise((done) => child.once('close', (code) => done({ code, out, err }))) };
}
const run = (db: string, args: string[], more: object = {}): Promise<Ended> => start(db, args, more).ended;
const report = (r: Ended): BackupReport => {
  assert.equal(r.out.split('\n').length, 2, '結果は1行だけ');
  const json = JSON.parse(r.out) as BackupReport;
  assert.equal(r.code, json.ok ? 0 : 1);
  return json;
};
async function device(port: number, code?: string, store = new MemoryStore()): Promise<Cloud> {
  const d = await Cloud.open({ url: `http://127.0.0.1:${port}`, store, mergeMs: 0 });
  if (code) await d.register(code, 'ひみつの端末名');
  return d;
}

test('動いているサーバーの控えを、強制終了をはさみながら取り、別の場所に戻して起動すると、受け取ったと返したものが全部ある', { timeout: 60_000 }, async () => {
  const [db, to] = [join(dir, 'a', 'a.db'), join(dir, 'a-backup')];
  const person = cli(db, 'person', 'add', 'ひみつの名前', '--admin');
  let s = await serve(db, 0, { EISCLOUD_FREE_GB: '0' });
  const d = await device(s.port, cli(db, 'code', person));
  const g = await d.write((w) => w.createGroup('notes', 'private'));
  const outputs: string[] = [];
  let [n, stop] = [0, false];
  const texts = new Map<string, string>();
  const writing = (async () => {
    for (; !stop; n++) {
      const text = `ひみつの中身${n}${'。'.repeat(n * 50)}`;
      const file = await d.addFile(g, new Blob([text]));
      await d.write((w) => {
        w.put(g, `i${n}`, `ひみつ${n}`, [file]);
        w.put(g, 'same', n);
      });
      assert.equal(await d.sync(), 'ok');
      assert.equal(await d.sendFiles(), 'ok');
      assert.equal(await d.sync(), 'ok');
      texts.set(file, text);
    }
  })();

  // 用意していない場所には書かない。フォルダを作りもしない
  assert.equal(report(await run(db, ['backup', to])).ok, false);
  mkdirSync(to);
  assert.equal(report(await run(db, ['backup', to])).error, 'not_prepared');
  assert.deepEqual(readdirSync(to), []);
  let done = 0;
  for (let i = 0; i < 25; i++) {
    const { child, ended } = start(db, ['backup', to, '--new']);
    await wait(i * 4);
    child.kill('SIGKILL');
    const r = await ended;
    if (r.code === 0) done++;
    outputs.push(r.out, r.err);
  }
  const acknowledged = n;
  const last = await run(db, ['backup', to, '--new']);
  const r = report(last);
  assert.deepEqual([r.ok, r.saved, r.error, r.broken, r.damaged, r.repaired], [true, true, null, 0, 0, 0], JSON.stringify(r));
  outputs.push(last.out, last.err);
  assert.ok(acknowledged > 3, `${acknowledged}`);
  stop = true;
  await writing;

  // 動いている間は、戻せない。控えは取れる
  const refused = await run(db, ['restore', to]);
  assert.deepEqual([refused.code, refused.out], [1, '']);
  assert.match(refused.err, /動いています/);
  assert.equal(await d.sync(), 'ok');
  const list = await run(db, ['backups', to]);
  assert.equal(list.code, 0);
  assert.ok(list.out.trim().split('\n').length >= Math.max(1, Math.min(done, 1)));
  const checked = await run(db, ['check', to]);
  assert.equal(checked.code, 0, checked.err);
  outputs.push(refused.err, list.out, checked.out);
  outputs.push(s.output());
  await kill(s.child, 'SIGKILL');

  // 別の機械の、空の場所。戻すのも、どこで強制終了してもやり直せる
  const other = join(dir, 'else', 'b.db');
  for (let i = 0; i < 25; i++) {
    const { child, ended } = start(other, ['restore', to]);
    await wait(i * 4);
    child.kill('SIGKILL');
    const r = await ended;
    outputs.push(r.out, r.err);
    // どこで止まっても、次のコマンドが続きをするか、前のまま（人がいない）
    const people = cli(other, 'person', 'list');
    assert.ok(people === '' || people === `${person}\tひみつの名前\t持ち主`, people);
  }
  const restored = await run(other, ['restore', to]);
  assert.equal(restored.code, 0, restored.err);
  outputs.push(restored.out, restored.err);
  s = await serve(other, 0, { EISCLOUD_FREE_GB: '0' });
  const fresh = await device(s.port, cli(other, 'code', person));
  assert.equal(await fresh.sync(), 'ok');
  const items = new Map((await fresh.items('notes')).map((i) => [i.id, i]));
  for (let i = 0; i < acknowledged; i++) {
    const item = items.get(`i${i}`)!;
    assert.equal(item.data, `ひみつ${i}`);
    assert.equal(await (await fresh.openFile(g, item.files![0]!.id)).text(), texts.get(item.files![0]!.id));
  }
  assert.ok(Number(items.get('same')!.data) >= acknowledged - 1);
  // 名前、中身、ID、鍵、人の秘密は、どこにも出さない
  const kept = new DatabaseSync(other, { readOnly: true });
  const { secret } = kept.prepare('SELECT secret FROM people').get() as { secret: string };
  kept.close();
  for (const out of outputs) {
    assert.doesNotMatch(out, /ひみつ|panic/);
    for (const id of [person, secret, g, ...texts.keys()]) assert.ok(!out.includes(id));
  }
  await kill(s.child, 'SIGTERM');
});

test('読み書きが止まったら、待ち続けずに失敗として終わる。同時には1つしか控えを取らない', async () => {
  const [db, to] = [join(dir, 'c', 'c.db'), join(dir, 'c-backup')];
  cli(db, 'person', 'add', 'one');
  mkdirSync(to);
  // 一度も動かしていないサーバーには、控えるものがない
  assert.equal(report(await run(db, ['backup', to, '--new'])).error, 'never_started');
  await begin(db);
  const first = report(await run(db, ['backup', to, '--new']));
  assert.equal(first.lastOk, first.at);
  // 読んでも返ってこないファイル。控えの側のパイプは、待たずに断る（guarded.test.ts）ので、同じ見張りを、サーバーの側で見る
  const name = 'ab'.repeat(16);
  execFileSync('mkfifo', [join(dir, 'c/c.files/whole', name)]);
  side(db).run('INSERT INTO strays VALUES (?, 1, 1, ?, 0)', name, Date.now() + 1e9);
  const from = performance.now();
  const stuck = run(db, ['backup', to], { EISCLOUD_BACKUP_STALL: '2' });
  await wait(700);
  const second = report(await run(db, ['backup', to]));
  assert.deepEqual([second.ok, second.error, second.lastOk], [false, 'running', first.at]);
  const r = report(await stuck);
  assert.deepEqual([r.ok, r.saved, r.error, r.lastOk], [false, false, 'stalled', first.at]);
  assert.ok(performance.now() - from < 10_000);
  // サーバーのほうは、使い続けられる
  assert.match(cli(db, 'person', 'list'), /one/);
});

test('サーバーが写しを作っている間に、控えのフォルダを、データのフォルダへのリンクに替えられても、データベースは消えない', async () => {
  const [home, share] = [join(dir, 'swap'), join(dir, 'share')];
  const [db, to, away] = [join(home, 'x.db'), join(share, 'to'), join(share, 'away')];
  mkdirSync(to, { recursive: true });
  cli(db, 'person', 'add', 'one');
  await begin(db);
  side(db).run("CREATE TABLE big AS WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 3000) SELECT randomblob(10000) AS b FROM n");
  const first = report(await run(db, ['backup', to, '--new']));
  assert.ok(first.ok);
  const { ended } = start(db, ['backup', to]);
  while (!existsSync(`${db}.copy`)) await new Promise((done) => setImmediate(done));
  renameSync(to, away);
  symlinkSync(home, to);
  const r = report(await ended);
  assert.deepEqual([r.ok, r.saved, r.error, r.lastOk], [false, false, 'moved', first.at], '指定した場所には、控えがない');
  assert.deepEqual(readdirSync(home).filter((n) => !n.startsWith('x.')), [], '控えを、データのフォルダに書かない');
  assert.match(cli(db, 'person', 'list'), /one/);
  assert.equal(readdirSync(away).filter((n) => n.endsWith('.list')).length, 2);
  // 次の回は、はじめに気づく
  assert.equal(report(await run(db, ['backup', to])).error, 'backup_place');
});

test('控えのフォルダが、データのフォルダと同じか、その中か、外側なら、どのコマンドも使わない。道の書き方にはよらない', async () => {
  const root = join(dir, 'place');
  const [db, files] = [join(root, 'data', 'x.db'), join(root, 'big', 'files')];
  const more = { EISCLOUD_FILES: files };
  cli(db, 'person', 'add', 'one');
  await kill((await serve(db, 0, more)).child, 'SIGTERM');
  const good = join(root, 'good');
  mkdirSync(good);
  assert.ok(report(await run(db, ['backup', good, '--new'], more)).ok);
  const refuses = async (to: string, commands = [['backup', to], ['backup', to, '--new'], ['backups', to], ['check', to], ['restore', to], ['backup-key', 'check', to, '--key-file', KEY_FILE]], env: object = more) => {
    const before = readdirSync(to);
    for (const args of commands) {
      const r = await run(db, args, env);
      assert.equal(r.code, 1, args.join(' '));
      if (args[0] === 'backup') assert.equal(report(r).error, 'backup_place', to);
      else assert.match(r.err, /データのフォルダと同じか、その中か、その外側/, args.join(' '));
    }
    assert.deepEqual(readdirSync(to), before);
  };
  mkdirSync(join(root, 'data', 'deep', 'in'), { recursive: true });
  mkdirSync(join(files, 'in'));
  symlinkSync(join(root, 'data'), join(root, 'link'));
  symlinkSync(join(root, 'data', 'deep', 'in'), join(root, 'far'));
  for (const to of [join(root, 'data'), join(root, 'data', 'deep', 'in'), files, join(files, 'whole'), join(files, 'in'), join(root, 'big'), root, dir, '/', join(root, 'link'), join(root, 'far'), join(root, 'good', '..', 'data')]) await refuses(to);
  // 隣は使える。道にリンクがあってもよい
  symlinkSync(good, join(root, 'way'));
  assert.ok(report(await run(db, ['backup', join(root, 'way')], more)).ok);

  // 新しい機械で、まだないデータのフォルダを、控えの中に作らせない。見るだけなら、どこからでもできる
  const cwd = process.cwd();
  process.chdir(good);
  try {
    assert.equal((await run('', ['check', '.'])).code, 0);
    assert.match((await run('', ['restore', '.'])).err, /データのフォルダと同じか/);
  } finally {
    process.chdir(cwd);
  }
  const fresh = join(root, 'fresh', 'x.db');
  assert.match((await run(fresh, ['restore', good], { EISCLOUD_FILES: join(good, 'new', 'files') })).err, /データのフォルダと同じか/);
  assert.deepEqual(readdirSync(good).filter((n) => !/^(2\d{7}-|files$|eiscloud-backup$)/.test(n)), []);
  assert.equal((await run(fresh, ['restore', good])).code, 0);
});

test('控えなしで作り直したサーバーに、HTTP でつなぎ直す。端末は、外されたのではなく作り直されたと分かる', async () => {
  const [db, again] = [join(dir, 'd.db'), join(dir, 'e.db')];
  const person = cli(db, 'person', 'add', 'one', '--admin');
  let s = await serve(db);
  const store = new MemoryStore();
  const d = await device(s.port, cli(db, 'code', person), store);
  const g = await d.write((w) => w.createGroup('notes', 'private'));
  await d.write((w) => w.put(g, 'a', 'x'));
  assert.equal(await d.sync(), 'ok');
  const { port } = s;
  cli(db, 'device', 'remove', cli(db, 'device', 'list').split('\t')[0]!);
  assert.equal(await d.sync(), 'unregistered');
  assert.equal(d.rebuilt, false);
  await kill(s.child, 'SIGTERM');

  s = await serve(again, port);
  assert.equal(await d.sync(), 'unregistered');
  assert.equal(d.rebuilt, true);
  // 鍵のない相手への返事は、作り直しても、尋ね方によらず同じ
  const ask = async (key: string | null, path: string) => {
    const res = await fetch(`http://127.0.0.1:${port}${path}`, { method: 'POST', headers: key ? { authorization: `Bearer ${key}` } : {}, body: '{}' });
    const head = Object.fromEntries([...res.headers].filter(([k]) => k !== 'date'));
    return [res.status, head, await res.text()];
  };
  const plain = await ask(null, '/v1/sync');
  assert.equal(plain[0], 401);
  assert.match((plain[1] as Record<string, string>)['x-eiscloud']!, /^[0-9a-f]{32}$/);
  for (const [key, path] of [['x', '/v1/sync'], [null, '/v1/nothing'], ['x', '/v1/files/begin']] as const) assert.deepEqual(await ask(key, path), plain);

  const code = cli(again, 'rebuild', 'one', '--admin');
  assert.match(code, /^\w{4}-\w{4}$/);
  await d.register(code, 'd');
  assert.equal(d.rebuilt, false);
  assert.equal(await d.sync(), 'ok');
  assert.equal(cli(again, 'person', 'list'), `${person}\tone\t持ち主`);

  // 引き継ぐ人を足しただけなら、取り消せる
  const lost = 'f'.repeat(32);
  assert.equal(cli(again, 'person', 'add', 'two', '--id', lost), lost);
  const cancel = (id: string) => spawnSync(BIN, ['person', 'cancel', id], { env: env(again), encoding: 'utf8' });
  assert.equal(cancel(lost).status, 0);
  assert.equal(cancel(lost).status, 1);
  assert.match(cancel(person).stderr, /取り消せません/);
  assert.equal(cli(again, 'person', 'list'), `${person}\tone\t持ち主`);
  const fresh = await device(port, cli(again, 'code', person));
  assert.equal(await fresh.sync(), 'ok');
  assert.deepEqual((await fresh.items('notes')).map((i) => i.data), ['x']);
  assert.doesNotMatch(s.output(), new RegExp(`${person}|${code}`));
  await kill(s.child, 'SIGTERM');
});

test('--id で引き継いだ人がつないだあとに本人の端末が見つかったら、README のとおりに作り直すと、家族が入れたファイルの中身も戻る', async () => {
  const home = join(dir, 'g');
  const at = (name: string) => join(home, name, 'eiscloud.db');
  mkdirSync(join(home, 'data'), { recursive: true });
  const more = { EISCLOUD_FREE_GB: '0' };
  const settle = async (...ds: Cloud[]): Promise<void> => {
    for (let i = 0; i < 3; i++) for (const d of ds) {
      assert.equal(await d.sync(), 'ok');
      assert.equal(await d.sendFiles(), 'ok');
    }
  };
  // 1回目：a と b が使っていたサーバー
  const first = join(home, 'first.db');
  const [a, b] = [cli(first, 'person', 'add', 'a', '--admin'), cli(first, 'person', 'add', 'b')];
  let s = await serve(first, 0, more);
  const { port } = s;
  const [ours, theirs] = [await device(port, cli(first, 'code', a)), await device(port, cli(first, 'code', b))];
  const hidden = await theirs.write((w) => w.createGroup('notes', 'private'));
  const own = await theirs.addFile(hidden, new Blob(['bだけのファイル']));
  await theirs.write((w) => w.put(hidden, 'x', 'bの秘密', [own]));
  const shared = await theirs.write((w) => w.createGroup('notes', 'family'));
  await settle(theirs, ours);
  const file = await ours.addFile(shared, new Blob(['aが入れたファイル']));
  await ours.write((w) => w.put(shared, 'y', '家族', [file]));
  await settle(ours, theirs);
  await kill(s.child, 'SIGTERM');

  // 控えなしで作り直し、引き継ぐ人がつなぐ
  s = await serve(at('data'), port, more);
  await ours.register(cli(at('data'), 'rebuild', 'a', '--admin'), 'd');
  await settle(ours);
  cli(at('data'), 'person', 'add', 'b', '--id', b);
  await settle(await device(port, cli(at('data'), 'code', b)));
  assert.throws(() => cli(at('data'), 'person', 'cancel', b), /取り消せません/);
  await assert.rejects(theirs.register(cli(at('data'), 'code', b), 'd'), { code: 'person_taken' });
  await kill(s.child, 'SIGTERM');

  // README に書いてあるコマンドを、そのまま打つ
  const [, commands] = /```sh\n([^`]*data-new[^`]*)```/.exec(readFileSync(join(import.meta.dirname, '../README.md'), 'utf8'))!;
  execFileSync('sh', ['-ec', commands!], { cwd: home });
  s = await serve(at('data-new'), port, more);
  await ours.register(cli(at('data-new'), 'rebuild', 'a', '--admin'), 'd');
  await theirs.register(cli(at('data-new'), 'rebuild', 'b'), 'd');
  await settle(ours, theirs, ours);
  assert.deepEqual((await theirs.items('notes')).map((i) => i.data).sort(), ['bの秘密', '家族']);
  assert.equal(await (await theirs.openFile(shared, file)).text(), 'aが入れたファイル');
  assert.equal(await (await theirs.openFile(hidden, own)).text(), 'bだけのファイル');
  assert.ok(!JSON.stringify(await ours.items('notes')).includes('bの秘密'));
  await assert.rejects(ours.openFile(hidden, own));
  await kill(s.child, 'SIGTERM');
});

test('動いている間に、ほかのコマンドを動かしても、サーバーがデータベースに掛けたロックは外れない', { skip: process.platform !== 'linux' }, async () => {
  const [db, to] = [join(dir, 'l', 'l.db'), join(dir, 'l-backup')];
  const person = cli(db, 'person', 'add', 'a', '--admin');
  const s = await serve(db, 0, { EISCLOUD_FREE_GB: '0' });
  // 外れていると、よそのプログラムが「だれも使っていない」と見て、まだ写していない書き込みを片づけることがある
  const locks = (): string[] => {
    const inodes = [db, `${db}-shm`].map((f) => `:${statSync(f).ino}`);
    const lines = readFileSync('/proc/locks', 'utf8').split('\n').map((l) => l.trim().split(/\s+/).slice(1));
    const ours = lines.filter((l) => l[3] === String(s.child.pid) && inodes.some((n) => l[4]!.endsWith(n)));
    // 読んでいる間に一覧が変わると、同じ行が重なって出ることがある。見たいのは、外れたロックがないことだけ
    return [...new Set(ours.map((l) => l.join(' ')))].sort();
  };
  const before = locks();
  assert.equal(new Set(before.map((l) => l.split(' ')[4])).size, 2, 'データベースと -shm の両方');
  mkdirSync(to);
  const d = await device(s.port, cli(db, 'code', person));
  const g = await d.write((w) => w.createGroup('notes', 'private'));
  for (const args of [['backup', to, '--new'], ['backup', to], ['person', 'add', 'b'], ['person', 'list'], ['device', 'list'], ['rebuild', 'c'], ['waiting'], ['waiting', 'drop', '--yes'], ['check', to]]) {
    assert.equal((await run(db, args)).code, 0, args.join(' '));
    await d.write((w) => w.put(g, 'x', args[0]!));
    assert.equal(await d.sync(), 'ok');
    assert.deepEqual(locks(), before, args.join(' '));
  }
  await kill(s.child, 'SIGTERM');
});

test('控えのコマンドの使い方', async () => {
  const db = join(dir, 'f', 'f.db');
  const fails = (args: string[], message: RegExp) => {
    const r = spawnSync(BIN, args, { env: env(db), encoding: 'utf8' });
    assert.equal(r.status, 1);
    assert.match(r.stderr, message, args.join(' '));
    assert.doesNotMatch(r.stderr, /panic/);
  };
  for (const args of [['backup'], ['backups'], ['check'], ['restore'], ['rebuild']]) fails(args, /使い方/);
  assert.throws(() => readdirSync(join(dir, 'f')), '使い方が違うだけなら、何も作らない');
  const to = join(dir, 'f-backup');
  fails(['backups', to], /できませんでした|ありません/);
  mkdirSync(to);
  fails(['restore', to], /できませんでした|ありません/);
  fails(['check', to], /できませんでした|ありません/);
  await begin(db);
  cli(db, 'backup', to, '--new');
  fails(['restore', to, '20000101-000000'], /その控えはありません/);
  fails(['rebuild', 'x'.repeat(65)], /長すぎ/);
  const [name] = cli(db, 'backups', to).split('\t');
  assert.match(cli(db, 'restore', to, name!), new RegExp(`${name} に戻しました[^]*要らなくなったら消して`));

  // 一番新しいものが壊れていたら、前のものを使ったと伝える
  assert.match(cli(db, 'check', to), /全部読めて/);
  await begin(db);
  await wait(1100);
  cli(db, 'backup', to);
  const [newest] = cli(db, 'backups', to).split('\t');
  assert.notEqual(newest, name);
  writeFileSync(join(to, `${newest}.list`), 'x');
  fails(['backups', to], /壊れているものが 1 個/);
  fails(['check', to], /一番新しい控えではないかもしれません/);
  assert.match(cli(db, 'restore', to), new RegExp(`${name} に戻しました[^]*一番新しい控えではないかもしれません`));
});

import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { after, test } from 'node:test';
import { Cloud } from '../src/client/index.ts';
import { MemoryStore } from '../src/client/store.ts';
import { BIN, KEY_FILE, children, cli, kill, serve, side } from './process.ts';
import { Opener, TEST_KEY } from './sealed.ts';
import type { BackupReport } from './testkit.ts';

// 控えの鍵のコマンドと、待っているファイルのコマンドを、本番の実行ファイルで動かす
const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
after(() => {
  for (const c of children) c.kill('SIGKILL');
  rmSync(dir, { recursive: true, force: true });
});
const OTHER_KEY = '000G-40R4-0M30-E209-185G-R38E-1W81-24GK-2GAH-C5RR-34D1-P70X-3RFT-XW8R';
interface Ended { code: number | null; out: string }
const env = (db: string, key: string | undefined): NodeJS.ProcessEnv => ({ ...process.env, EISCLOUD_DB: db, EISCLOUD_FREE_GB: '0', EISCLOUD_BACKUP_KEY: key ?? '' });
const run = (db: string, key: string | undefined, args: string[], input = ''): Ended => {
  const r = spawnSync(BIN, args, { env: env(db, key), input, encoding: 'utf8' });
  return { code: r.status, out: r.stdout + r.stderr };
};
/** 本物の端末の中で動かす。wait が画面に出たら、text を打つ */
const typed = (db: string, key: string | undefined, args: string[], wait: string, text: string): Promise<Ended> => {
  const quote = (s: string): string => `'${s.replaceAll("'", `'\\''`)}'`;
  const child = spawn('script', ['-qec', [BIN, ...args].map(quote).join(' '), '/dev/null'], { env: env(db, key), stdio: ['pipe', 'pipe', 'pipe'] });
  let [out, sent] = ['', false];
  child.stdout.on('data', (d) => {
    out += d;
    if (!sent && out.includes(wait)) {
      sent = true;
      child.stdin.write(text);
    }
  });
  return new Promise((done) => child.once('close', (code) => done({ code, out })));
};
const report = (db: string, key: string | undefined, ...args: string[]): BackupReport => JSON.parse(run(db, key, ['backup', ...args]).out) as BackupReport;
const begin = async (name: string): Promise<{ db: string; to: string }> => {
  const [home, to] = [join(dir, name), join(dir, `${name}-to`)];
  mkdirSync(home);
  mkdirSync(to);
  const db = join(home, 'x.db');
  cli(db, 'person', 'add', 'one');
  const s = await serve(db);
  await kill(s.child, 'SIGTERM');
  return { db, to };
};
const wait = (ms: number): Promise<void> => new Promise((done) => setTimeout(done, ms));
const PROMPT = 'そのまま Enter）';

test('鍵がないか、正しく置かれていなければ、控えを失敗にして、何も書かない', async () => {
  const { db, to } = await begin('a');
  const keys = join(dir, 'a-keys');
  mkdirSync(keys);
  const file = (name: string, text: string, mode = 0o600): string => {
    const path = join(keys, name);
    writeFileSync(path, text);
    chmodSync(path, mode);
    return path;
  };
  const inside = join(dir, 'a', 'backup.key');
  writeFileSync(inside, TEST_KEY, { mode: 0o600 });
  const link = join(keys, 'link');
  symlinkSync(inside, link);
  const at = join(to, 'backup.key');
  writeFileSync(at, TEST_KEY, { mode: 0o600 });
  for (const [key, error] of [
    [undefined, 'no_key'], [join(keys, 'nothing'), 'no_key'], [keys, 'no_key'], [file('open', TEST_KEY, 0o640), 'key_permission'], [file('empty', ''), 'key_shape'],
    [file('typo', TEST_KEY.replace('7', '8')), 'key_typo'], [inside, 'key_place'], [link, 'key_place'], [at, 'key_place'],
  ] as const) {
    const r = report(db, key, to, '--new');
    assert.deepEqual([r.ok, r.saved, r.error], [false, false, error], error);
    assert.deepEqual(readdirSync(to), ['backup.key']);
  }
  rmSync(at);
  assert.ok(report(db, file('good', ` ${TEST_KEY.toLowerCase()}\n\n`), to, '--new').ok);
  // 違う鍵に替えたら、同じ場所には書かない
  const files = readdirSync(to);
  assert.equal(report(db, file('other', OTHER_KEY), to, '--new').error, 'other_key');
  assert.deepEqual(readdirSync(to), files);
});

test('鍵を作る。もうあれば上書きせず、失敗したら何も残さない。画面のほかには出さない', async () => {
  const { db } = await begin('b');
  const key = join(dir, 'b-keys', 'deep', 'backup.key');
  assert.equal(run(db, undefined, ['backup-key', 'new']).code, 1);
  const inside = run(db, join(dir, 'b', 'k'), ['backup-key', 'new']);
  assert.match(inside.out, /外に置いて/);
  assert.ok(!existsSync(join(dir, 'b', 'k')));
  const made = run(db, key, ['backup-key', 'new']);
  assert.equal(made.code, 0, made.out);
  const text = readFileSync(key, 'utf8').trim();
  assert.equal(new Opener(text).raw.length, 32);
  assert.deepEqual([statSync(key).mode & 0o777, statSync(join(key, '..')).mode & 0o777, statSync(key).nlink], [0o600, 0o700, 1]);
  assert.deepEqual(readdirSync(join(key, '..')), ['backup.key']);
  const again = run(db, key, ['backup-key', 'new']);
  assert.deepEqual([again.code, /もうあります/.test(again.out), readFileSync(key, 'utf8').trim()], [1, true, text]);
  // 書けない場所と、いっぱいのディスク。書きかけを残さない
  for (const path of ['/dev/full/x', '/proc/backup.key']) assert.equal(run(db, path, ['backup-key', 'new']).code, 1);
  const locked = join(dir, 'b-locked');
  mkdirSync(locked, { mode: 0o500 });
  if (process.getuid?.() !== 0) assert.equal(run(db, join(locked, 'k'), ['backup-key', 'new']).code, 1);
  assert.deepEqual(readdirSync(locked), []);
  const limited = spawnSync('sh', ['-c', `ulimit -f 0; exec '${BIN}' backup-key new`], { env: env(db, join(dir, 'b-keys', 'small')), encoding: 'utf8' });
  assert.notEqual(limited.status, 0);
  assert.ok(!existsSync(join(dir, 'b-keys', 'small')));

  const shown = run(db, key, ['backup-key', 'show']);
  assert.match(shown.out, /端末の画面にだけ/);
  for (const r of [made, again, shown, inside]) assert.ok(!r.out.includes(text) && !r.out.includes(text.slice(0, 9)));
  // 端末では、別の画面に出し、Enter で消して、元の画面に戻す
  const screen = await typed(db, key, ['backup-key', 'show'], '消えます', '\n');
  assert.equal(screen.code, 0);
  const [before, after] = screen.out.split(text) as [string, string];
  assert.ok(before.includes('\x1b[?1049h'));
  assert.match(after, /消えます[^]*\x1b\[2J\x1b\[H\x1b\[\?1049l$/);
});

test('写した鍵を端末で打って確認したときだけ、確認した時刻が残り、控えの結果に出る。鍵を替えたら、確認し直しになる', async () => {
  const { db, to } = await begin('c');
  assert.equal(run(db, KEY_FILE, ['backup-key', 'check', to], TEST_KEY).code, 1, 'まだ控えがない');
  const first = report(db, KEY_FILE, to, '--new');
  assert.deepEqual([first.ok, first.keyChecked], [true, null]);
  const check = ['backup-key', 'check', to];
  // ファイルやほかのコマンドから渡した鍵では、開けても、残さない
  for (const r of [run(db, KEY_FILE, check, TEST_KEY), run(db, KEY_FILE, [...check, '--key-file', KEY_FILE])]) {
    assert.deepEqual([r.code, /開けました[^]*記録しません/.test(r.out)], [0, true], r.out);
  }
  for (const [text, message] of [[TEST_KEY.replace('7', '8'), /打ち間違い/], [TEST_KEY.slice(5), /鍵の形/], [OTHER_KEY, /この控えの鍵ではありません/], ['', /やめました/]] as const) {
    const r = await typed(db, KEY_FILE, check, PROMPT, `${text}\n`);
    assert.match(r.out, message);
    assert.equal(r.code, 1);
    assert.ok(text === '' || !r.out.includes(text), '打った鍵を画面に出さない');
  }
  assert.equal(report(db, KEY_FILE, to).keyChecked, null);
  const r = await typed(db, KEY_FILE, check, PROMPT, `${TEST_KEY}\n`);
  assert.match(r.out, /記録しました/);
  assert.ok(!r.out.includes(TEST_KEY));
  const { keyChecked } = report(db, KEY_FILE, to);
  assert.ok(Math.abs(Date.parse(keyChecked!) - Date.now()) < 60_000);
  assert.ok(!readdirSync(join(dir, 'c')).some((n) => n !== 'x.files' && readFileSync(join(dir, 'c', n)).includes(TEST_KEY)));

  // 鍵を替える：新しい場所に取り直す
  const [other, fresh] = [join(dir, 'c-other.key'), join(dir, 'c-to2')];
  writeFileSync(other, OTHER_KEY, { mode: 0o600 });
  mkdirSync(fresh);
  assert.equal(report(db, other, fresh, '--new').keyChecked, null);
  // 前の鍵は、いま使っている鍵ではないので、残さない
  assert.match((await typed(db, other, check, PROMPT, `${TEST_KEY}\n`)).out, /使っている鍵ではないので/);
  assert.equal(report(db, other, fresh).keyChecked, null);
});

test('別の機械で、鍵の文字と控えのフォルダだけから戻せる。鍵は引数では受け取らない', async () => {
  const { db, to } = await begin('d');
  assert.ok(report(db, KEY_FILE, to, '--new').ok);
  const people = cli(db, 'person', 'list');
  const other = (n: number): string => join(dir, `d-other${n}`, 'x.db');
  const ways: (() => Ended | Promise<Ended>)[] = [
    () => run(other(0), undefined, ['restore', to, '--key-stdin'], `${TEST_KEY}\n`),
    () => typed(other(1), undefined, ['restore', to, '--key-stdin'], PROMPT, `${TEST_KEY.toLowerCase()}\n`),
    () => run(other(2), undefined, ['restore', to, '--key-file', KEY_FILE]),
  ];
  for (const [n, way] of ways.entries()) {
    const r = await way();
    assert.equal(r.code, 0, r.out);
    assert.ok(!r.out.toUpperCase().includes(TEST_KEY));
    assert.equal(cli(other(n), 'person', 'list'), people);
  }
  assert.equal(run(other(3), undefined, ['check', to, '--key-stdin'], TEST_KEY).code, 0);
  assert.equal(run(other(3), undefined, ['backups', to, '--key-stdin'], TEST_KEY).code, 0);
  assert.match(run(other(3), undefined, ['restore', to, '--key-stdin'], OTHER_KEY).out, /この控えの鍵ではありません/);
  assert.match(run(other(3), undefined, ['restore', to]).out, /鍵のファイルがありません/);
  for (const args of [['restore', to, `--key=${TEST_KEY}`], ['backup-key', 'check', to, TEST_KEY], ['check', to, '--key-stdin', '--key-file', KEY_FILE]]) {
    const r = run(other(3), KEY_FILE, args);
    assert.deepEqual([r.code, /使い方/.test(r.out), r.out.includes(TEST_KEY)], [1, true, false]);
  }
  assert.ok(!existsSync(other(3)));
});

test('控えから戻したあと、待っているファイルの量と期限を見て、人が決めて消せる。いっぱいで断るときは、その量をログに書く', async () => {
  const { db, to } = await begin('e');
  let s = await serve(db, 0, { EISCLOUD_FREE_GB: '0' });
  const [person] = cli(db, 'person', 'list').split('\t');
  const d = await Cloud.open({ url: `http://127.0.0.1:${s.port}`, store: new MemoryStore(), mergeMs: 0 });
  await d.register(cli(db, 'code', person!), 'd');
  const g = await d.write((w) => w.createGroup('notes', 'private'));
  assert.equal(await d.sync(), 'ok');
  assert.ok(report(db, KEY_FILE, to, '--new').ok);
  assert.match(run(db, KEY_FILE, ['waiting']).out, /ありません/);
  const id = await d.addFile(g, new Blob(['x'.repeat(5000)]));
  await d.write((w) => w.put(g, 'a', 'x', [id]));
  for (let i = 0; i < 2; i++) {
    assert.equal(await d.sync(), 'ok');
    assert.equal(await d.sendFiles(), 'ok');
  }
  const { port } = s;
  await kill(s.child, 'SIGTERM');
  assert.equal(run(db, KEY_FILE, ['restore', to]).code, 0);
  // 数えるのは起動のとき。それまでは、「ない」とは言わず、消しもしない
  for (const args of [['waiting'], ['waiting', 'drop', '--yes']]) {
    const early = run(db, KEY_FILE, args);
    assert.deepEqual([early.code, /数えていません/.test(early.out)], [1, true], early.out);
  }
  assert.equal(readdirSync(join(dir, 'e/x.files/whole')).length, 1);

  s = await serve(db, port, { EISCLOUD_FREE_GB: '0', EISCLOUD_FILES_GB: '0.000006' });
  const seen = run(db, KEY_FILE, ['waiting']);
  const until = new Date(Date.now() + 180 * 86_400_000).toISOString().slice(0, 10);
  assert.ok(seen.out.includes('1 個') && seen.out.includes(until), seen.out);
  // 別の端末のファイルが入らない。断った理由が、ログで分かる
  const e = await Cloud.open({ url: `http://127.0.0.1:${port}`, store: new MemoryStore(), mergeMs: 0 });
  await e.register(cli(db, 'code', person!), 'e');
  const g2 = await e.write((w) => w.createGroup('notes', 'private'));
  const big = await e.addFile(g2, new Blob(['y'.repeat(3000)]));
  await e.write((w) => w.put(g2, 'b', 'y', [big]));
  assert.equal(await e.sync(), 'ok');
  await e.sendFiles();
  const full = s.output().split('\n').find((l) => l.includes('"event":"full"'))!;
  const { at: _, ...line } = JSON.parse(full) as Record<string, unknown>;
  assert.deepEqual({ ...line, waitingUntil: String(line['waitingUntil']).slice(0, 10) }, { event: 'full', used: 5000, limit: 6000, waitingFiles: 1, waitingBytes: 5000, waitingUntil: until });

  const kept = run(db, KEY_FILE, ['waiting', 'drop']);
  assert.deepEqual([kept.code, /1 個[^]*消していません[^]*--yes/.test(kept.out)], [1, true], kept.out);
  assert.equal(readdirSync(join(dir, 'e/x.files/whole')).length, 1);
  assert.match(run(db, KEY_FILE, ['waiting', 'drop', '--yes']).out, /1 個、0.0 MB を消しました/);
  assert.deepEqual(readdirSync(join(dir, 'e/x.files/whole')), []);
  assert.match(run(db, KEY_FILE, ['waiting']).out, /ありません/);
  await e.sync();
  assert.equal(await e.sendFiles(), 'ok');
  await kill(s.child, 'SIGTERM');
  const after = new DatabaseSync(db, { readOnly: true });
  assert.equal(after.prepare('SELECT count(*) AS n FROM strays').get()!['n'], 0);
  after.close();
});

test('待っているファイルを消している間に起動したサーバーは、終わるのを待つ。消したファイルの記録は残らず、消す途中で強制終了しても起動できる', { timeout: 60_000 }, async () => {
  for (const killed of ['しない', '消す前', '消す途中']) {
    const { db } = await begin(`drop-${killed}`);
    const whole = join(dir, `drop-${killed}`, 'x.files/whole');
    for (let i = 0; i < 300; i++) writeFileSync(join(whole, randomBytes(16).toString('hex')), 'x');
    await kill((await serve(db)).child, 'SIGTERM'); // 記録のないファイルとして数える
    // データベースを横から止めて、消し始める所で待たせる
    rmSync(`${db}.waiting.lock`);
    const side = new DatabaseSync(db, { timeout: 5000 });
    side.exec('BEGIN IMMEDIATE');
    const drop = spawn(BIN, ['waiting', 'drop', '--yes'], { env: env(db, undefined) });
    const ended = new Promise((done) => drop.once('close', done));
    while (!existsSync(`${db}.waiting.lock`)) await wait(1);
    await wait(100);
    const server = spawn(BIN, ['serve'], { env: { ...env(db, undefined), EISCLOUD_PORT: '0' } });
    children.add(server);
    let log = '';
    const saw = (text: string) => new Promise<void>((go, fail) => {
      const look = () => log.includes(text) && go();
      server.stdout.on('data', look);
      server.once('exit', () => fail(new Error(log)));
      look();
    });
    for (const from of [server.stdout, server.stderr]) from.prependListener('data', (d) => (log += d));
    await saw('"event":"waiting","for":"drop"');
    assert.ok(!log.includes('listening'), log);
    if (killed === '消す前') drop.kill('SIGKILL');
    side.exec('ROLLBACK');
    side.close();
    if (killed === '消す途中') {
      while (readdirSync(whole).length > 290) await wait(1);
      drop.kill('SIGKILL');
    }
    await ended;
    await saw('"event":"listening"');
    const look = new DatabaseSync(db, { readOnly: true });
    const names = (look.prepare('SELECT name FROM strays').all() as { name: string }[]).map((r) => r.name).sort();
    look.close();
    assert.deepEqual(names, readdirSync(whole).sort());
    if (killed !== '消す途中') assert.equal(names.length, killed === 'しない' ? 0 : 300);
    server.removeAllListeners('exit');
    await kill(server, 'SIGTERM');
    children.delete(server);
  }
});

/** 控えのあとに届いた3つのファイルが、使う件を待っているサーバー */
async function waitingFor(name: string) {
  const { db, to } = await begin(name);
  let s = await serve(db, 0, { EISCLOUD_FREE_GB: '0' });
  const [person] = cli(db, 'person', 'list').split('\t');
  const d = await Cloud.open({ url: `http://127.0.0.1:${s.port}`, store: new MemoryStore(), mergeMs: 0 });
  await d.register(cli(db, 'code', person!), 'd');
  const g = await d.write((w) => w.createGroup('notes', 'private'));
  const settle = async (): Promise<void> => {
    for (let i = 0; i < 4; i++) {
      assert.equal(await d.sync(), 'ok');
      await d.sendFiles();
    }
  };
  await settle();
  assert.ok(report(db, KEY_FILE, to, '--new').ok);
  const texts = ['one', 'two', 'three'];
  for (const text of texts) {
    const id = await d.addFile(g, new Blob([text]));
    await d.write((w) => w.put(g, text, 'x', [id]));
  }
  await settle();
  const base = side(db);
  const files = texts.map((item) => base.get<{ id: string; size: number; hash: string; name: string }>(
    'SELECT f.id, f.size, f.hash, f.name FROM uses u JOIN files f ON f.n = u.file WHERE u.item = ?', item)!);
  const { port } = s;
  await kill(s.child, 'SIGTERM');
  assert.equal(run(db, KEY_FILE, ['restore', to]).code, 0);
  s = await serve(db, port, { EISCLOUD_FREE_GB: '0' });
  const whole = join(dir, name, 'x.files/whole');
  assert.deepEqual(readdirSync(whole).sort(), files.map((f) => f.name).sort());
  /** 全部の件に、中身がそろっているか */
  const complete = async (): Promise<boolean> => {
    const items = await d.items('notes');
    if (items.length !== 3 || items.some((i) => i.files![0]!.missing)) return false;
    return files.every((f) => existsSync(join(whole, f.name)));
  };
  return { db, base, g, person: person!, files, whole, settle, complete, s };
}

test('先に尋ねられて記録に戻った、使われていないファイルも、待っているものとして出し、消せる。使っているもの、送り終えたばかりのもの、送りかけは消さない', async () => {
  const { db, base, g, person, files, whole, settle, complete, s } = await waitingFor('adopt');
  // 件より先に、ファイルだけを尋ねる
  const post = async (path: string, body: object, key?: string): Promise<Record<string, unknown>> => {
    const headers = { 'content-type': 'application/json', ...(key ? { authorization: `Bearer ${key}` } : {}) };
    const r = await fetch(`http://127.0.0.1:${s.port}${path}`, { method: 'POST', headers, body: JSON.stringify(body) });
    assert.equal(r.status, 200);
    return await r.json() as Record<string, unknown>;
  };
  const { key } = await post('/v1/register', { code: cli(db, 'code', person), name: 'f' }) as { key: string };
  const [one, two] = files;
  for (const f of [one, two]) {
    const { id, size, hash } = f!;
    assert.equal((await post('/v1/files/begin', { group: g, id, size, hash, ask: true }, key))['done'], true);
  }
  // 2つ目には、使う版がある
  base.run("INSERT INTO uses SELECT group_id, 'x', 'v', 0, id, size, hash, n FROM files WHERE name = ?", two!.name);
  // ふつうに送り終えたが、まだ使っていないものと、送りかけ
  const sent = randomBytes(16).toString('hex');
  writeFileSync(join(whole, sent), 'sent');
  base.run("INSERT INTO files (group_id, id, person, size, hash, name, done, at) VALUES (?, 'sent', ?, 4, 'h', ?, 1, ?)", g, person, sent, Date.now());
  await post('/v1/files/begin', { group: g, id: randomBytes(16).toString('hex'), size: 9 }, key);

  const seen = run(db, KEY_FILE, ['waiting']);
  const until = new Date(Date.now() + 180 * 86_400_000).toISOString().slice(0, 10);
  assert.ok(seen.out.includes('2 個') && seen.out.includes(until), seen.out);
  assert.match(run(db, KEY_FILE, ['waiting', 'drop', '--yes']).out, /2 個、0.0 MB を消しました/);
  assert.deepEqual(readdirSync(whole).sort(), [two!.name, sent].sort());
  assert.match(run(db, KEY_FILE, ['waiting']).out, /ありません/);
  assert.deepEqual(base.all('SELECT done, count(*) AS n FROM files GROUP BY done ORDER BY done').map((r) => ({ ...(r as object) })), [{ done: 0, n: 1 }, { done: 1, n: 2 }]);
  assert.equal(base.get<{ n: number }>('SELECT count(*) AS n FROM strays')!.n, 0);
  // 使う件を持つ端末が、あとからつながったら、送り直せる
  await settle();
  assert.equal(await complete(), true);
  await kill(s.child, 'SIGTERM');
});

test('待っているファイルを消す途中で強制終了しても、動き続けているサーバーが続きを片づけ、送り直せる。まだ消しているなら、手を出さない', async () => {
  const { db, base, files, whole, settle, complete, s } = await waitingFor('stuck');
  // 消し始める前の所で、順番を取ったまま止める
  rmSync(`${db}.waiting.lock`);
  const block = new DatabaseSync(db, { timeout: 5000 });
  block.exec('BEGIN IMMEDIATE');
  const drop = spawn(BIN, ['waiting', 'drop', '--yes'], { env: env(db, KEY_FILE) });
  children.add(drop);
  const ended = new Promise((done) => drop.once('close', done));
  while (!existsSync(`${db}.waiting.lock`)) await wait(1);
  await wait(50);
  drop.kill('SIGSTOP');
  block.exec('ROLLBACK');
  block.close();
  // 1つはファイルを消したところ、もう1つは消す前。どちらも、記録は「消している途中」
  base.run('UPDATE strays SET due = 2 WHERE name IN (?, ?)', files[0]!.name, files[1]!.name);
  rmSync(join(whole, files[0]!.name));
  await settle();
  assert.equal(await complete(), false);
  assert.equal(base.get<{ n: number }>('SELECT count(*) AS n FROM strays WHERE due = 2')!.n, 2);
  drop.kill('SIGKILL');
  await ended;
  children.delete(drop);
  await settle();
  assert.equal(await complete(), true);
  assert.equal(base.get<{ n: number }>('SELECT count(*) AS n FROM strays WHERE whole = 1')!.n, 0);
  await kill(s.child, 'SIGTERM');
});

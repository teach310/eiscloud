import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { closeSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { type AddressInfo, connect } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { type TestContext, test } from 'node:test';
import { DEVICE, Program } from './device.ts';
import { cli, kill, serve, side } from './process.ts';
import { Authority, front } from './tls.ts';

// Rust 版の端末を、本物の通信で、本物のサーバーにつなぐ

const MB = 1024 * 1024;
async function site(t: TestContext) {
  const dir = mkdtempSync(join(tmpdir(), 'eiscloud-device-'));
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
  const start = async (name: string): Promise<Program> => {
    const p = await Program.start(join(dir, name), `http://127.0.0.1:${port}`);
    programs.push(p);
    return p;
  };
  return {
    dir, port, start, db: side(db),
    code: () => cli(db, 'code', person),
    /** 登録した端末 */
    device: async (name: string): Promise<Program> => {
      const p = await start(name);
      assert.equal(await p.ask('register', cli(db, 'code', person)), 'ok');
      return p;
    },
    restart: async (while_: () => Promise<void>): Promise<void> => {
      await kill(child, 'SIGKILL');
      await while_();
      ({ child } = await serve(db, port, env));
    },
    file: (name: string, size: number): { path: string; bytes: Buffer } => {
      const [path, bytes] = [join(dir, name), randomBytes(size)];
      writeFileSync(path, bytes);
      return { path, bytes };
    },
  };
}
const until = async (what: () => boolean | Promise<boolean>): Promise<void> => {
  const end = Date.now() + 20_000;
  while (!(await what())) {
    assert.ok(Date.now() < end, '20秒たっても、そうならない');
    await new Promise((done) => setTimeout(done, 5));
  }
};

test('登録して、書いて、ファイルを送ると、別の端末で同じ中身になる。サーバーが止まっていても書けて、動けば届く', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.device('one'), await s.device('two')];
  const g = await one.ask('group');
  assert.equal(await one.ask('many', g, 450, 5000), 'ok'); // 1回では送りきれない量
  const files = [s.file('a', 0), s.file('b', 1), s.file('c', 4 * MB), s.file('d', 9 * MB + 5)];
  const ids: string[] = [];
  await s.restart(async () => {
    for (const [i, f] of files.entries()) ids.push(await one.ask('attach', g, `f${i}`, f.path));
    assert.equal(await one.ask('sync'), 'offline');
    assert.equal(await one.ask('send'), 'offline');
  });
  assert.equal(await one.ask('send'), 'ok');
  assert.equal(await one.ask('pending'), '0');
  assert.equal(await two.ask('sync'), 'ok');
  assert.equal(await two.ask('items', g), await one.ask('items', g));
  const to = join(s.dir, 'got');
  mkdirSync(to);
  assert.equal(await two.ask('open', g, to, ...ids), String(13 * MB + 6));
  for (const [i, f] of files.entries()) assert.ok(readFileSync(join(to, ids[i]!)).equals(f.bytes));
});

test('送っている途中、受け取っている途中で強制終了しても、続きから始まり、同じ中身になる', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.device('one'), await s.device('two')];
  const g = await one.ask('group');
  const f = s.file('big', 60 * MB);
  const id = await one.ask('attach', g, 'a', f.path);
  assert.equal(await one.ask('sync'), 'ok');
  one.tell('send');
  const parts = () => s.db.get<{ n: number }>('SELECT count(*) AS n FROM parts')!.n;
  await until(() => parts() >= 3);
  await one.kill();
  const there = parts();
  assert.ok(there >= 3 && there < 15, `${there}`);
  const again = await s.start('one');
  // 落ちた端末が持っていた、送る役の期限（15秒）が切れるまでは送らない
  await until(async () => (await again.ask('send')) === 'ok' && (await again.ask('pending')) === '0');
  assert.equal(await two.ask('sync'), 'ok');

  const to = join(s.dir, 'got');
  mkdirSync(to);
  two.tell('open', g, to, id);
  const got = () => two.rows<{ n: number }>('SELECT count(*) AS n FROM hashes')[0]!.n;
  await until(() => got() >= 3);
  await two.kill();
  const had = got();
  assert.ok(had >= 3 && had < 15, `${had}`);
  const next = await s.start('two');
  assert.equal(await next.ask('open', g, to, id), String(60 * MB));
  assert.ok(readFileSync(join(to, id)).equals(f.bytes));
});

test('写しを増やさずに渡し、指定した場所に受け取る。途中で強制終了しても、続きから受け取り、端末の置き場には何も残らない', async (t) => {
  process.env['EISCLOUD_KEEP'] = 'no';
  t.after(() => delete process.env['EISCLOUD_KEEP']);
  const s = await site(t);
  const [one, two] = [await s.device('one'), await s.device('two')];
  const g = await one.ask('group');
  const f = s.file('big', 60 * MB);
  const path = join(await one.ask('staging'), 'copy');
  copyFileSync(f.path, path);
  const [id, hash] = (await one.ask('place', g, 'a', path)).split(' ') as [string, string];
  assert.ok(!existsSync(path));
  const bodies = (p: Program) => (existsSync(join(p.dir, 'bodies')) ? readdirSync(join(p.dir, 'bodies')) : []);
  assert.equal(await one.ask('send'), 'ok');
  assert.deepEqual([await one.ask('pending'), bodies(one)], ['0', []]);

  assert.equal(await two.ask('sync'), 'ok');
  const to = join(s.dir, 'to');
  two.tell('save', g, id, to);
  // 受け取り終わるまでは、to の名前はなく、同じフォルダの書きかけに入る
  const temp = () => readdirSync(s.dir).find((n) => n.startsWith('.eiscloud-') && !n.endsWith('.p'));
  const got = () => (temp() ? statSync(join(s.dir, temp()!)).size : 0);
  await until(() => got() >= 12 * MB);
  await two.kill();
  const had = got();
  assert.ok(had < 60 * MB, `${had}`);
  assert.ok(!existsSync(to));
  const { ino } = statSync(join(s.dir, temp()!));
  const next = await s.start('two');
  assert.equal(await next.ask('save', g, id, to), hash);
  assert.deepEqual([statSync(to).ino, statSync(to).nlink, temp(), readFileSync(to).equals(f.bytes), bodies(next)], [ino, 1, undefined, true, []]);
});

test('run で動かしていると、書いたらすぐ、ファイルも一緒に届き、もう1台にも伝わる', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.device('one'), await s.device('two')];
  const g = await one.ask('group');
  assert.equal(await one.ask('run', 3_600_000), 'ok');
  assert.equal(await two.ask('run', 50), 'ok');
  await one.ask('many', g, 3, 10);
  const id = await one.ask('attach', g, 'f', s.file('x', 5 * MB).path);
  await until(async () => (await two.ask('items', g)) === '4 42');
  assert.equal(await one.ask('files'), `here:${5 * MB}/${5 * MB} `);
  mkdirSync(join(s.dir, 'got'));
  assert.equal(await two.ask('open', g, join(s.dir, 'got'), id), String(5 * MB));
  // 止めたら、もう送らない
  assert.equal(await one.ask('stop'), 'ok');
  await one.ask('many', g, 1, 20);
  await new Promise((done) => setTimeout(done, 200));
  assert.equal(await one.ask('pending'), '1');
});

test('途中の機械が、JSON でない返事や、とちゅうで切れた返事をしたら、つながらないのと同じ。書いたものは残る', async (t) => {
  const s = await site(t);
  const one = await s.device('one');
  const g = await one.ask('group');
  assert.equal(await one.ask('sync'), 'ok');
  await one.ask('many', g, 1, 10);
  await one.kill();
  const replies: [number, string][] = [[502, '<html>bad gateway</html>'], [200, '<html>please sign in</html>'], [200, ''], [200, '{"status":"ok",']];
  let next = 0;
  const middle = createServer((_, res) => void res.writeHead(replies[next]![0]).end(replies[next]![1]));
  await new Promise<void>((done) => middle.listen(0, '127.0.0.1', done));
  t.after(() => middle.close());
  const there = await Program.start(join(s.dir, 'one'), `http://127.0.0.1:${(middle.address() as AddressInfo).port}`);
  t.after(() => there.kill());
  for (; next < replies.length; next++) assert.equal(await there.ask('sync'), 'offline', replies[next]![1]);
  assert.equal(await there.ask('pending'), '1');
  await there.kill();
  const back = await s.start('one');
  assert.deepEqual([await back.ask('sync'), await back.ask('pending')], ['ok', '0']);
});

test('登録した端末でも、暗号にならない道でほかの機械につなぐ設定なら、何も送らずに断る', async (t) => {
  const s = await site(t);
  const one = await s.device('one');
  await one.ask('stop');
  await one.kill();
  // 受けた接続の、相手のポート
  const came: (number | undefined)[] = [];
  const other = createServer((_, res) => void res.end('{}')).on('connection', (c) => came.push(c.remotePort));
  await new Promise<void>((done) => other.listen(0, done));
  t.after(() => other.close());
  const { port } = other.address() as AddressInfo;
  const input = join(s.dir, 'stdin');
  writeFileSync(input, 'sync\n');
  for (const url of [`http://localhost:${port}`, `http://0.0.0.0:${port}`, `http://[::ffff:127.0.0.1]:${port}`, 'http://192.0.2.1:8080', 'http://example.com']) {
    // 断らずに始まったら同期するように、sync を渡す。読まずに終わるので、パイプに書くと EPIPE になることがある。ファイルにする
    const stdin = openSync(input, 'r');
    try {
      assert.equal(execFileSync(DEVICE, [join(s.dir, 'one'), url], { encoding: 'utf8', stdio: [stdin, 'pipe', 'inherit'] }), 'Insecure\n', url);
    } finally {
      closeSync(stdin);
    }
  }
  // execFileSync の間はイベントが回らず、来た接続をまだ受け取っていない。接続は来た順に受け取るので、
  // 目印の接続を受け取れば、その前のものは出そろっている
  const mark = connect(port, '127.0.0.1');
  t.after(() => mark.destroy());
  await once(mark, 'connect');
  const mine = mark.localPort;
  await until(() => came.includes(mine));
  mark.destroy();
  assert.deepEqual(came, [mine]);
});

test('https でつなぐと、同じように同期とファイルのやりとりができる', async (t) => {
  const s = await site(t);
  const authority = new Authority(join(s.dir, 'ca.der'));
  const f = await front(s.port, { ...authority.server('localhost'), minVersion: 'TLSv1.3' });
  t.after(f.close);
  const programs: Program[] = [];
  t.after(async () => void (await Promise.all(programs.map((p) => p.kill()))));
  const device = async (name: string) => {
    const p = await Program.start(join(s.dir, name), `https://localhost:${f.port}`, [], [authority.ca]);
    programs.push(p);
    assert.equal(await p.ask('register', s.code()), 'ok');
    return p;
  };
  const [one, two] = [await device('one'), await device('two')];
  const g = await one.ask('group');
  assert.equal(await one.ask('many', g, 300, 5000), 'ok');
  const file = s.file('a', 9 * MB + 5);
  const id = await one.ask('attach', g, 'f', file.path);
  assert.deepEqual([await one.ask('send'), await one.ask('pending')], ['ok', '0']);
  assert.equal(await two.ask('sync'), 'ok');
  assert.equal(await two.ask('items', g), await one.ask('items', g));
  mkdirSync(join(s.dir, 'got'));
  assert.equal(await two.ask('open', g, join(s.dir, 'got'), id), String(9 * MB + 5));
  assert.ok(readFileSync(join(s.dir, 'got', id)).equals(file.bytes));
});

test('相手の証明書を確かめられなければ、鍵も中身も送らず、つながらないことにする', async (t) => {
  const s = await site(t);
  const one = await s.device('one');
  const g = await one.ask('group');
  await one.ask('many', g, 1, 10);
  await one.kill();
  const [mine, other] = [new Authority(join(s.dir, 'ca.der')), new Authority(join(s.dir, 'other.der'))];
  const good = mine.server('localhost');
  const cases: [string, Parameters<typeof front>[1], string[]][] = [
    ['知らない認証局', other.server('localhost'), [mine.ca]],
    ['別の名前', mine.server('example.com'), [mine.ca]],
    ['期限切れ', mine.server('localhost', -60_000), [mine.ca]],
    ['ブラウザが信じていない認証局', good, []],
    ['古い版だけを話す相手', { ...good, maxVersion: 'TLSv1.2' }, [mine.ca]],
  ];
  for (const [name, options, ca] of cases) {
    const f = await front(s.port, options);
    const p = await Program.start(join(s.dir, 'one'), `https://localhost:${f.port}`, [], ca);
    const got = [await p.ask('sync'), await p.ask('pending')];
    await p.kill();
    const { connections, bytes } = f.seen();
    f.close();
    assert.deepEqual([got, connections > 0, bytes], [['offline', '2'], true, 0], name);
  }
  const f = await front(s.port, good);
  t.after(f.close);
  const p = await Program.start(join(s.dir, 'one'), `https://localhost:${f.port}`, [], [mine.ca]);
  t.after(() => p.kill());
  assert.deepEqual([await p.ask('sync'), await p.ask('pending')], ['ok', '0']);
});

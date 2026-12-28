/** 1人や、登録のない相手が、接続と仕事の順番を占めようとしても、ほかの人が使えること。時間ではなく、できたかと、順番で見る */
import assert from 'node:assert/strict';
import { mkdtempSync, readdirSync, readlinkSync, rmSync } from 'node:fs';
import { type Socket, connect } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { after, test } from 'node:test';
import { children, cli, kill, serve, side } from './process.ts';

const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
after(() => {
  for (const c of children) c.kill('SIGKILL');
  rmSync(dir, { recursive: true, force: true });
});
const wait = (ms: number) => new Promise<void>((done) => setTimeout(done, ms));
const until = async (what: string, ok: () => boolean) => {
  for (let i = 0; !ok(); i++) {
    assert.ok(i < 400, what);
    await wait(50);
  }
};
let dbs = 0;

async function start() {
  const db = join(dir, `${dbs++}.db`);
  const [owner, member] = [cli(db, 'person', 'add', 'one', '--admin'), cli(db, 'person', 'add', 'two')];
  const s = await serve(db, 0, { EISCLOUD_FREE_GB: '0' });
  /** 毎回、新しい接続で送る */
  const post = async (path: string, key: string | null, body: unknown) => {
    const headers = { connection: 'close', ...(key ? { authorization: `Bearer ${key}` } : {}) };
    const res = await fetch(`http://127.0.0.1:${s.port}${path}`, { method: 'POST', headers, body: JSON.stringify(body) });
    return { status: res.status, body: (await res.json()) as Record<string, unknown> };
  };
  const register = async (person: string) => (await post('/v1/register', null, { code: cli(db, 'code', person), name: 'd' })).body['key'] as string;
  const sync = async (key: string, ...ops: object[]) => {
    const r = await post('/v1/sync', key, { token: null, tab: null, now: 0, ops: ops.map((o) => ({ at: 0, base: 0, baseVer: null, ...o })) });
    return r.status === 200 ? (r.body['results'] as { status: string }[]).map((x) => x.status) : [`${r.status}`];
  };
  /** つないで raw を送り、そのままにする。got に、返ってきたものがたまる */
  const hold = (raw: string): Promise<Socket & { got: string }> => new Promise((done) => {
    const c = Object.assign(connect(s.port, '127.0.0.1', () => c.write(raw, () => done(c))), { got: '' });
    c.on('data', (d) => (c.got += d.toString()));
    c.on('error', () => done(c));
  });
  return { ...s, db, owner, member, post, register, sync, hold };
}
const request = (path: string, key: string | null, body: string, length = body.length): string =>
  `POST ${path} HTTP/1.1\r\nhost: x\r\n${key ? `authorization: Bearer ${key}\r\n` : ''}content-length: ${length}\r\n\r\n${body}`;
const EMPTY = JSON.stringify({ token: null, tab: null, now: 0, ops: [] });

test('登録のない相手が、いくつ接続を開いたままにしても、登録済みの端末はつなげ、途中の送信も切られない', async () => {
  const s = await start();
  const key = await s.register(s.owner);
  const code = cli(s.db, 'code', s.member);
  // 本文を途中まで送って、続けている端末
  const slow = await s.hold(request('/v1/sync', key, EMPTY.slice(0, 5), EMPTY.length));
  await s.sync(key);
  // 何も送らない、見出しの途中、登録の本文の途中、違う鍵で断られたあと
  const kinds = ['', 'POST /v1/sync HTTP/1.1\r\nhost: x\r\n', request('/v1/register', null, '{', 100), request('/v1/sync', 'x'.repeat(43), '')];
  const strangers: Socket[] = [];
  for (let round = 0; round < 3; round++) {
    strangers.push(...(await Promise.all(Array.from({ length: 200 }, (_, i) => s.hold(kinds[i % kinds.length]!)))));
    for (let i = 0; i < 5; i++) assert.deepEqual(await s.sync(key, { uid: `${round}-${i}`, kind: 'group', group: `${s.owner}.${'a'.repeat(32)}`, service: 'notes' }), ['ok']);
  }
  // はじめての端末も登録でき、鍵のない相手への返事は、いつもと同じ
  assert.equal((await s.post('/v1/register', null, { code, name: 'd' })).status, 200);
  assert.deepEqual(await s.post('/v1/sync', null, {}), { status: 401, body: { error: 'unauthorized' } });
  await until('居座る相手が切られない', () => strangers.filter((c) => !c.destroyed).length <= 80);
  assert.ok(!slow.destroyed);
  slow.write(EMPTY.slice(5));
  await until('続けていた送信に返事が来ない', () => slow.got.startsWith('HTTP/1.1 200'));
  for (const c of [slow, ...strangers]) c.destroy();
  await kill(s.child, 'SIGTERM');
});

test('登録済みの1人が、いくつ接続を開いたままにしても、ほかの人はつなげる', async () => {
  const s = await start();
  const [mine, theirs] = [await s.register(s.owner), await s.register(s.member)];
  const held = await Promise.all(Array.from({ length: 300 }, () => s.hold(request('/v1/sync', theirs, '{', 1000))));
  for (let i = 0; i < 5; i++) assert.deepEqual(await s.sync(mine), []);
  // 1人の分を超えた接続は、断られるか、切られる
  await until('1人の分を超えて、つながったまま', () => held.filter((c) => c.got === '' && !c.destroyed).length <= 40);
  const answers = held.map((c) => c.got).filter((got) => got !== '');
  assert.ok(answers.length > 0 && answers.every((got) => got.startsWith('HTTP/1.1 503')), answers.find((got) => !got.startsWith('HTTP/1.1 503')) ?? '返事がない');
  for (const c of held) c.destroy();
  await kill(s.child, 'SIGTERM');
});

test('端末を外したら、外す前からの接続が持っていた席も、すぐに空く', async () => {
  const s = await start();
  const [lost, mine] = [await s.register(s.owner), await s.register(s.owner)];
  const { id } = side(s.db).get<{ id: string }>('SELECT id FROM devices ORDER BY created_at LIMIT 1') ?? assert.fail();
  const held = await Promise.all(Array.from({ length: 60 }, () => s.hold(request('/v1/sync', lost, '{', 1000))));
  await until('1人の分が埋まらない', () => held.filter((c) => c.got === '' && !c.destroyed).length <= 40);
  assert.deepEqual(await s.sync(mine), ['503']);
  cli(s.db, 'device', 'remove', id);
  // 相手は、何もやめていない。黙っている相手を切る 30 秒より、ずっと早く空く
  let r = ['503'];
  for (const end = Date.now() + 15_000; r[0] === '503' && Date.now() < end; await wait(200)) r = await s.sync(mine);
  assert.deepEqual(r, []);
  await until('外した端末の接続が残っている', () => held.every((c) => c.destroyed || c.readyState !== 'open'));
  assert.deepEqual(await s.sync(lost), ['401']);
  await kill(s.child, 'SIGTERM');
});

test('登録を始めたあとで、登録のない相手がいくら来ても、番号だけが使われることはない', async () => {
  const s = await start();
  const body = JSON.stringify({ code: cli(s.db, 'code', s.owner), name: 'd' });
  // 横から書き込みの順番を取り、登録の仕事を、始まったところで止めておく
  const lock = new DatabaseSync(s.db);
  lock.exec('BEGIN IMMEDIATE');
  const mine = await s.hold(request('/v1/register', null, body));
  for (let i = 0; i < 5; i++) {
    await wait(100);
    assert.equal((await s.post('/v1/sync', null, {})).status, 401);
  }
  const strangers = await Promise.all(Array.from({ length: 200 }, () => s.hold('')));
  await until('あふれた分が切られない', () => strangers.filter((c) => c.readyState === 'open').length <= 80);
  lock.exec('ROLLBACK');
  lock.close();
  await until('登録の返事が来ない', () => mine.got !== '' || mine.readyState !== 'open');
  assert.match(mine.got, /^HTTP\/1.1 200 [^]*"key":"/);
  for (const c of [mine, ...strangers]) c.destroy();
  await kill(s.child, 'SIGTERM');
});

test('1人が大きなまとまりの共有を何度も切り替えても、ほかの人の同期は、その間に割り込める', async () => {
  const s = await start();
  const [mine, theirs] = [await s.register(s.owner), await s.register(s.member)];
  const group = `${s.member}.${'a'.repeat(32)}`;
  assert.deepEqual(await s.sync(theirs, { uid: 'g', kind: 'group', group, service: 'notes' }), ['ok']);
  side(s.db).run(`WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 20000)
    INSERT INTO items SELECT ?, 'i' || i, '1', 0, 'v', 1, i, i, NULL, ?, 1, 0, i, NULL, 0, NULL FROM c`, group, s.member);
  let uid = 0;
  const flip = (scope: string) => ({ uid: `s${uid++}`, kind: 'share', group, base: Number.MAX_SAFE_INTEGER, scope, seen: null, shown: ['v'], cancels: [] });
  // 1回の同期に並べても、重い切り替えが済んだ所までの結果だけが返り、残りは送り直せる
  const ops = [flip('private'), flip('family'), flip('private'), flip('family'), flip('private')];
  assert.deepEqual(await s.sync(theirs, ...ops), ['ok', 'ok']);
  assert.deepEqual(await s.sync(theirs, ...ops.slice(2)), ['ok', 'ok']);
  assert.deepEqual(await s.sync(theirs, ...ops.slice(4)), ['ok']);
  // 消した件ばかりのまとまりでも同じ。切り替えのたびに、消した件も全部見る
  const dead = `${s.member}.${'b'.repeat(32)}`;
  assert.deepEqual(await s.sync(theirs, { uid: 'd', kind: 'group', group: dead, service: 'notes' }), ['ok']);
  side(s.db).run(`WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 20000)
    INSERT INTO items SELECT ?, 'i' || i, NULL, 1, 'v', 1, i, i, NULL, ?, 1, 0, i, 'w', 0, NULL FROM c`, dead, s.member);
  const more = ['family', 'private', 'family', 'private', 'family'].map((scope) => ({ ...flip(scope), group: dead }));
  assert.deepEqual(await s.sync(theirs, ...more), ['ok']);
  assert.deepEqual(await s.sync(theirs, ...more), ['ok', 'ok', 'ok']);
  // 全部同時に頼む
  let finished = 0;
  const heavy = Array.from({ length: 24 }, async () => {
    const r = await s.sync(theirs, flip('private'), flip('family'));
    finished++;
    return r;
  });
  await Promise.race(heavy);
  const before = finished;
  assert.deepEqual(await s.sync(mine), []);
  const passed = finished - before;
  assert.ok(passed <= 6, `${passed} 個の重い仕事のあとまで待たされた`);
  for (const r of await Promise.all(heavy)) assert.deepEqual(r, ['ok', 'ok']);
  await kill(s.child, 'SIGTERM');
});

test('データベースの側が塞がっている間に切れた接続は、席も仕事も残さない', { skip: process.platform !== 'linux' }, async () => {
  const s = await start();
  const key = await s.register(s.owner);
  const group = `${s.owner}.${'a'.repeat(32)}`;
  const sockets = (): number => {
    const fds = `/proc/${s.child.pid}/fd`;
    return readdirSync(fds).filter((n) => {
      try {
        return readlinkSync(join(fds, n)).startsWith('socket:');
      } catch {
        return false;
      }
    }).length;
  };
  const quiet = sockets();
  // 横から書き込みの順番を取ったままにすると、サーバーの書き込みは待たされる
  const side1 = new DatabaseSync(s.db);
  side1.exec('BEGIN IMMEDIATE');
  for (let round = 0; round < 8; round++) {
    const body = JSON.stringify({ token: null, tab: null, now: 0, ops: [{ uid: `r${round}`, kind: 'group', group, service: 'notes', at: 0 }] });
    const held = await Promise.all(Array.from({ length: 30 }, () => s.hold(request('/v1/sync', key, body))));
    await wait(100);
    for (const c of held) c.destroy();
  }
  await until('切れた接続が残っている', () => sockets() <= quiet + 1);
  const mine = s.sync(key);
  // 塞がっている間も、鍵のない相手には、待たせずに断る
  assert.equal((await s.post('/v1/sync', null, {})).status, 401);
  side1.exec('ROLLBACK');
  side1.close();
  assert.deepEqual(await mine, []);
  // 切れた相手の仕事は、始まっていた1つか2つのほかは、していない
  const done = side(s.db).get<{ n: number }>('SELECT count(*) AS n FROM ops')!.n;
  assert.ok(done <= 3, `${done}`);
  await kill(s.child, 'SIGTERM');
});

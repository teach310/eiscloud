import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs';
import { connect } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { Cloud } from '../src/client/index.ts';
import { MemoryStore } from '../src/client/store.ts';
import { LIMITS } from '../src/shared/protocol.ts';
import { BIN, TESTKIT, children, cli, kill, serve, side } from './process.ts';

const MAX_BAD_CODES = 20;

const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
after(() => {
  for (const c of children) c.kill('SIGKILL'); // 途中で失敗したテストの残り
  rmSync(dir, { recursive: true, force: true });
});
let files = 0;
const newDb = (): string => join(dir, `${files++}.db`);

test('サーバーを強制終了しても、受け取ったと返したものは残り、二重にならない', async () => {
  const db = newDb();
  const person = cli(db, 'person', 'add', 'tester', '--admin');
  assert.equal(statSync(db).mode & 0o077, 0);
  let s = await serve(db);
  const { port } = s;
  const cloud = await Cloud.open({ url: `http://127.0.0.1:${port}`, store: new MemoryStore(), mergeMs: 0 });
  const newCode = () => cli(db, 'code', person); // 動いているサーバーの横から発行する
  await cloud.register(newCode(), 'writer');
  const g = await cloud.write((w) => w.createGroup('notes', 'private'));
  await cloud.sync();

  const confirmed = new Set<string>();
  let n = 0;
  for (let round = 0; round < 12; round++) {
    const dead = new Promise<void>((done) => setTimeout(() => void kill(s.child, 'SIGKILL').then(done), 15 + round * 9));
    let alive = true;
    void dead.then(() => (alive = false));
    while (alive) {
      const id = `i${n++}`;
      await cloud.write((w) => w.put(g, id, id));
      if ((await cloud.sync()) === 'ok') confirmed.add(id);
    }
    s = await serve(db, port);
    // 送り直す前に、別の端末から見て、返事をもらった分が全部あるか
    const check = await Cloud.open({ url: `http://127.0.0.1:${port}`, store: new MemoryStore() });
    await check.register(newCode(), 'checker');
    assert.equal(await check.sync(), 'ok');
    const there = new Set((await check.items('notes')).map((i) => i.id));
    for (const id of confirmed) assert.ok(there.has(id), `${id} が消えた`);
  }
  assert.equal(await cloud.sync(), 'ok');
  assert.ok(confirmed.size > 20);
  const last = await Cloud.open({ url: `http://127.0.0.1:${port}`, store: new MemoryStore() });
  await last.register(newCode(), 'last');
  await last.sync();
  assert.equal((await last.items('notes')).length, n);
  for (const id of ['i0', `i${n - 1}`]) assert.deepEqual((await last.history(g, id)).versions, []);
  await kill(s.child, 'SIGTERM');
  assert.equal(s.child.exitCode, 0);
});

async function start() {
  const file = newDb();
  const { child, port, output } = await serve(file);
  const url = `http://127.0.0.1:${port}`;
  const post = async (path: string, body: unknown, headers: Record<string, string> = {}, method = 'POST') => {
    const res = await fetch(url + path, { method, headers, ...(method === 'GET' ? {} : { body: typeof body === 'string' ? body : JSON.stringify(body) }) });
    return { status: res.status, text: await res.text() };
  };
  const accounts = {
    addPerson: (name: string, admin: boolean) => ({ id: cli(file, 'person', 'add', name, ...(admin ? ['--admin'] : [])) }),
    issueCode: (person: string) => ({ code: cli(file, 'code', person) }),
    removeDevice: (device: string) => cli(file, 'device', 'remove', device),
  };
  const join1 = async (person: string): Promise<{ key: string; device: string }> => {
    const r = await post('/v1/register', { code: accounts.issueCode(person).code, name: 'd' });
    return JSON.parse(r.text) as { key: string; device: string };
  };
  return { port, accounts, url, post, join: join1, output, db: side(file), close: () => kill(child, 'SIGTERM') };
}
const bearer = (key: string) => ({ authorization: `Bearer ${key}` });
const EMPTY_SYNC = { token: null, tab: null, now: 0, ops: [] };

test('登録のない相手には、何を尋ねられても同じ返事をする。名乗りのヘッダーは効かない', async () => {
  const s = await start();
  const admin = s.accounts.addPerson('Taro Test', true);
  const { key, device } = await s.join(admin.id);
  const probes = [
    await s.post('/v1/sync', EMPTY_SYNC),
    await s.post('/v1/sync', EMPTY_SYNC, { 'tailscale-user-login': 'Taro Test', 'x-forwarded-for': '127.0.0.1' }),
    await s.post('/v1/sync', EMPTY_SYNC, { 'tailscale-user-login': admin.id, 'x-webauth-user': admin.id }),
    await s.post('/v1/sync', EMPTY_SYNC, bearer('A'.repeat(43))),
    await s.post('/v1/sync', EMPTY_SYNC, { authorization: `Bearer ${admin.id}` }),
    await s.post('/v1/sync', 'not json'),
    await s.post('/no/such/path', {}),
    await s.post('/', '', {}, 'GET'),
    await s.post('/v1/register', { code: 'WRONGONE', name: 'x' }),
    await s.post('/v1/register', 'not json'),
    await s.post('/v1/register', { code: 'x'.repeat(10_000), name: 'x' }),
  ];
  for (const p of probes) assert.deepEqual([p.status, p.text], [401, '{"error":"unauthorized"}']);
  assert.equal((await s.post('/v1/sync', EMPTY_SYNC, bearer(key))).status, 200);
  // 外した端末にも、同じ返事だけ
  s.accounts.removeDevice(device);
  assert.deepEqual((await s.post('/v1/sync', EMPTY_SYNC, bearer(key))).text, probes[0]!.text);
  await s.close();
});

test('登録番号は1回だけ、10分だけ使える。間違いが続くと、正しい番号も受け付けない', async () => {
  const s = await start();
  const p = s.accounts.addPerson('one', true);
  const first = s.accounts.issueCode(p.id);
  const second = s.accounts.issueCode(p.id); // 新しい番号を出すと、前の番号は使えない
  assert.equal((await s.post('/v1/register', { code: first.code, name: 'd' })).status, 401);
  assert.equal((await s.post('/v1/register', { code: second.code.toLowerCase(), name: 'd' })).status, 200);
  assert.equal((await s.post('/v1/register', { code: second.code, name: 'd' })).status, 401);
  const third = s.accounts.issueCode(p.id);
  s.db.run('UPDATE codes SET expires_at = ?', Date.now() - 1);
  assert.equal((await s.post('/v1/register', { code: third.code, name: 'd' })).status, 401);
  for (let i = 0; i < MAX_BAD_CODES; i++) await s.post('/v1/register', { code: `BAD${i}`, name: 'd' });
  assert.equal((await s.post('/v1/register', { code: s.accounts.issueCode(p.id).code, name: 'd' })).status, 429);
  const stored = JSON.stringify(s.db.all('SELECT * FROM devices, codes'));
  assert.ok(!stored.includes(second.code.replace('-', '')));
  await s.close();
});

test('人を足す、番号を出す、ほかの人の端末を外す、は持ち主だけができる', async () => {
  const s = await start();
  const a = s.accounts.addPerson('one', true);
  const b = s.accounts.addPerson('two', false);
  const admin = await s.join(a.id);
  const member = await s.join(b.id);
  assert.ok(!JSON.stringify(s.db.all('SELECT * FROM devices')).includes(admin.key));
  const as = (d: { key: string }, path: string, body: unknown) => s.post(path, body, bearer(d.key));
  assert.equal((await as(member, '/v1/people/add', { name: 'three' })).status, 403);
  assert.equal((await as(member, '/v1/codes', { person: b.id })).status, 403);
  assert.equal((await as(member, '/v1/devices/remove', { device: admin.device })).status, 404);
  assert.ok(!(await as(member, '/v1/devices', {})).text.includes(admin.device));
  const added = JSON.parse((await as(admin, '/v1/people/add', { name: 'three' })).text) as { id: string };
  assert.equal((await as(admin, '/v1/codes', { person: added.id })).status, 200);
  assert.equal((await as(admin, '/v1/devices/remove', { device: member.device })).status, 200);
  assert.equal((await as(member, '/v1/me', {})).status, 401);
  await s.close();
});

test('壊れた入力や大きすぎる入力で落ちず、ほかの変更も止めない', async () => {
  const s = await start();
  const p = s.accounts.addPerson('one', true);
  const { key } = await s.join(p.id);
  const send = (body: unknown, path = '/v1/sync') => s.post(path, body, bearer(key));
  for (const body of [
    '', 'null', '[]', '"x"', '{', '['.repeat(500_000), '{"token":null}', { token: 5, now: 0, ops: [] },
    { token: null, now: 'x', ops: [] }, { token: null, now: 0, ops: {} }, { token: null, now: 0, ops: [null] },
    { token: null, now: 0, ops: [{ uid: '../x' }] },
    { token: null, now: 0, ops: Array.from({ length: LIMITS.opsPerRequest + 1 }, (_, i) => ({ uid: `u${i}` })) },
  ]) assert.equal((await send(body)).status, 400);
  const real = (JSON.parse((await send(EMPTY_SYNC)).text) as { token: string }).token;
  for (const token of ['', 'x', '1:2:3', "';--:1:1:0:x", real.replace(/:\d+:/, ':1:'), real.slice(0, -2), `${real}x`]) {
    assert.equal((await send({ token, now: 0, ops: [] })).status, 400, token);
  }
  // ほかの人に渡した印も使えない
  const { key: theirs } = await s.join(s.accounts.addPerson('two', false).id);
  assert.equal((await s.post('/v1/sync', { token: real, now: 0, ops: [] }, bearer(theirs))).status, 400);
  assert.equal((await send({ ...EMPTY_SYNC, tab: '../x' })).status, 400);
  for (const path of ['/v1/recover', '/v1/history', '/v1/trash', '/v1/codes', '/v1/devices/remove']) {
    for (const body of [[], { token: 1, before: 'x', group: 1 }, { token: 'x', groups: [1], items: 1, before: {} }]) {
      assert.equal((await send(body, path)).status, 400, path);
    }
  }
  const recover = { token: real, groups: [], items: [], drop: [], list: null };
  assert.equal((await send(recover, '/v1/recover')).status, 409);
  s.db.run("UPDATE meta SET value = 1 WHERE key = 'seq'"); // 控えから戻したのと同じ状態にする
  const junk = {
    ...recover, list: -5, drop: [{}, { group: 1, id: {} }, { group: `${p.id}.${'0'.repeat(32)}`, id: 'x' }],
    groups: [{}, { group: 5 }], items: [{}, { group: `${p.id}.${'0'.repeat(32)}`, id: 'x', ver: 'v', stamp: -1 }],
  };
  const answered = JSON.parse((await send(junk, '/v1/recover')).text) as { groups: string[]; items: string[] };
  assert.deepEqual([answered.groups, answered.items], [['invalid', 'invalid'], ['invalid', 'invalid']]);
  assert.equal((await send(`"${'x'.repeat(LIMITS.bodyBytes)}"`).catch(() => ({ status: 413 }))).status, 413);

  const group = `${p.id}.${'a'.repeat(32)}`;
  const put = { kind: 'put', group, at: 0, scope: 'private', base: 0, baseVer: null };
  const nest = (n: number) => JSON.parse('['.repeat(n) + ']'.repeat(n)) as unknown;
  const ops = [
    { uid: 'a', kind: 'group', group, service: 'notes', at: 0 },
    { uid: 'z', kind: 'share', group, scope: 'private', at: 0, base: 0, seen: 5, shown: [], cancels: [] },
    { uid: 'y', kind: 'share', group, scope: 'private', at: 0, base: 0, seen: null, shown: [], cancels: ['a', {}] },
    ...[['a', {}], 'a', undefined, Array.from({ length: LIMITS.shown + 1 }, () => 'a')].map((shown, i) => (
      { uid: `s${i}`, kind: 'share', group, scope: 'private', at: 0, base: 0, seen: null, shown, cancels: [] })),
    { ...put, uid: 'b', id: 'x', data: 'x'.repeat(LIMITS.dataBytes) }, { ...put, uid: 'c', id: '../x', data: 1 },
    { ...put, uid: 'd', id: 'x' }, { ...put, uid: 'e', id: 'x', data: 1, base: -1 }, { ...put, uid: 'f', id: 'x', data: 1, at: '0' },
    { ...put, uid: 'g', kind: 'explode' }, { uid: 'h' }, { ...put, uid: 'i', id: 'x', data: 1, scope: 'public' },
    { ...put, uid: 'j', id: 'nul', data: '\0\ud800' }, { ...put, uid: 'k', id: 'deep', data: nest(LIMITS.dataDepth) },
    { ...put, uid: 'm', id: 'deeper', data: nest(LIMITS.dataDepth + 1) },
    { ...put, uid: 'l', id: '__proto__', data: 1, at: 1e300 },
  ];
  const { results } = JSON.parse((await send({ token: null, now: -1e300, ops })).text) as { results: { uid: string; status: string }[] };
  assert.equal(results.filter((r) => r.status === 'ok').map((r) => r.uid).join(''), 'ajkl');
  assert.equal(results.filter((r) => r.status === 'invalid').length, 15);
  // 返事を作れないほど深いものが、紛れ込んで全体を止めない
  const abyss = `{"token":null,"now":0,"ops":[${JSON.stringify({ ...put, uid: 'n', id: 'abyss' }).slice(0, -1)},"data":${'['.repeat(100_000)}${']'.repeat(100_000)}}]}`;
  assert.match((await send(abyss)).text, /"uid":"n","status":"invalid"/);

  // 途中で切れる、HTTP ですらない、など
  for (const raw of ['garbage\r\n\r\n', `POST /v1/sync HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer ${key}\r\nContent-Length: 100\r\n\r\n{"a`]) {
    await new Promise<void>((done) => {
      const c = connect(s.port, '127.0.0.1', () => {
        c.write(raw);
        setTimeout(() => c.destroy(), 30);
      });
      c.on('close', () => done());
      c.on('error', () => undefined);
    });
  }
  assert.equal((await send(EMPTY_SYNC)).status, 200);
  await s.close();
});

test('ログに、中身、鍵、登録番号、人の名前、URL を書かない', async () => {
  const db = newDb();
  const person = cli(db, 'person', 'add', 'NAME-WORD', '--admin');
  const s = await serve(db);
  const url = `http://127.0.0.1:${s.port}`;
  const code = cli(db, 'code', person);
  const store = new MemoryStore();
  const cloud = await Cloud.open({ url, store });
  await cloud.register(code, 'DEVICE-WORD');
  const g = await cloud.write((w) => {
    const g = w.createGroup('service-word', 'private');
    w.put(g, 'id-word', 'DATA-WORD');
    return g;
  });
  assert.equal(await cloud.sync(), 'ok');
  await cloud.me();
  const { key } = (await store.tx('readonly', (tx) => tx.get('meta', 'me')))!.v as { key: string };
  await fetch(`${url}/PATH-WORD?q=${key}`, { method: 'POST', headers: bearer(key), body: '{"BODY-WORD": DATA-WORD' });
  await fetch(`${url}/v1/sync`, { method: 'POST', headers: bearer(key), body: '{"BODY-WORD": DATA-WORD' });
  await kill(s.child, 'SIGTERM');
  const out = s.output();
  assert.ok(out.includes('"/v1/sync"'));
  for (const word of ['-WORD', '-word', key, code, person, g]) assert.ok(!out.includes(word), word);
});

test('既定では、この機械の中からしかつながらない', async () => {
  const s = await serve(newDb());
  // 127.0.0.1 だけで待つので、同じ機械でも別の番地（127.0.0.2）からは届かない
  await assert.rejects(fetch(`http://127.0.0.2:${s.port}/v1/sync`, { method: 'POST' }));
  assert.equal((await fetch(`http://127.0.0.1:${s.port}/v1/sync`, { method: 'POST' })).status, 401);
  await kill(s.child, 'SIGTERM');
});

test('サーバーの中で失敗しても、そのリクエストだけが 500 になり、途中の変更は戻り、ほかは続く', async () => {
  const s = await start();
  const p = s.accounts.addPerson('one', true);
  const { key } = await s.join(p.id);
  const group = `${p.id}.${'a'.repeat(32)}`;
  const send = (ops: object[]) => s.post('/v1/sync', { token: null, now: 0, ops }, bearer(key));
  assert.equal((await send([{ uid: 'g', kind: 'group', group, service: 'notes', at: 0 }])).status, 200);
  const before = s.db.all('SELECT * FROM ops, devices, items');
  // 受け取り済みの uid で、まとまりの ID が壊れたものが来ると、SQL に渡せずに失敗する
  const failed = await send([{ uid: 'p', kind: 'put', group, at: 0, scope: 'private', base: 0, baseVer: null, id: 'x', data: 1 }, { uid: 'g', group: true }]);
  assert.deepEqual([failed.status, failed.text], [500, '{"error":"internal"}']);
  assert.deepEqual(s.db.all('SELECT * FROM ops, devices, items'), before);
  assert.equal((await send([])).status, 200);
  assert.match(s.output(), /"event":"error","kind":"unbindable"/);
  await s.close();
});

test('本番の実行ファイルに、試験用の入口は入っていない', () => {
  // 試験用の入口だけが知っている言葉。同じ調べ方で、試験用の実行ファイルからは見つかる
  for (const word of ['issueCode', 'pageRows', '知らない操作']) {
    assert.ok(readFileSync(TESTKIT).includes(word), word);
    assert.ok(!readFileSync(BIN).includes(word), word);
  }
  const r = spawnSync(BIN, ['testkit'], { input: '', env: { EISCLOUD_DB: newDb() }, encoding: 'utf8' });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /^使い方/);
});

test('コマンドの使い方', () => {
  const db = newDb();
  const fails = (...args: string[]): string => {
    const r = spawnSync(BIN, args, { env: { EISCLOUD_DB: db }, encoding: 'utf8' });
    assert.equal(r.status, 1);
    return r.stderr.trim();
  };
  assert.equal(cli(db, 'person', 'add', '--id', 'person-1', '--admin', '花子'), 'person-1');
  assert.equal(cli(db, 'person', 'add', '--id=person-2', '太郎'), 'person-2');
  assert.equal(cli(db, 'person', 'list'), 'person-1\t花子\t持ち主\nperson-2\t太郎');
  assert.match(cli(db, 'code', 'person-1'), /^[0-9A-Z]{4}-[0-9A-Z]{4}$/);
  assert.equal(cli(db, 'device', 'list'), '');
  assert.equal(fails('code', 'person-9'), 'その ID の人はいません');
  assert.equal(fails('device', 'remove', 'x'), 'その ID の端末はありません');
  assert.equal(fails('person', 'add', 'x'.repeat(65)), '名前が長すぎます');
  assert.equal(fails('person', 'add', 'x', '--id', '短い'), 'ID の形が正しくありません');
  for (const args of [[], ['person'], ['person', 'add'], ['code'], ['--help'], ['person', 'add', 'x', '--id']]) assert.match(fails(...args), /^使い方/);
});

import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { chmodSync, mkdtempSync, readFileSync, readdirSync, readlinkSync, renameSync, rmSync, statSync } from 'node:fs';
import { type IncomingMessage, request } from 'node:http';
import { type Socket, connect } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { Cloud } from '../src/client/index.ts';
import { MemoryStore } from '../src/client/store.ts';
import { LIMITS } from '../src/shared/protocol.ts';
import { children, cli, kill, serve, side } from './process.ts';

const PART = LIMITS.partBytes;
const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
after(() => {
  for (const c of children) c.kill('SIGKILL');
  rmSync(dir, { recursive: true, force: true });
});
const sha = (b: string | Buffer) => createHash('sha256').update(b).digest('hex');
const pieces = (all: Buffer) => Array.from({ length: Math.ceil(all.length / PART) }, (_, i) => all.subarray(i * PART, (i + 1) * PART));
const hashOf = (all: Buffer) => sha(pieces(all).map(sha).join(''));
const wait = (ms: number) => new Promise<void>((done) => setTimeout(done, ms));
let dbs = 0;

/** /tmp はメモリの上にあり小さいので、ディスクのほうの空きは見ない */
const ENV = { EISCLOUD_FREE_GB: '0' };

async function start(env: NodeJS.ProcessEnv = {}) {
  const db = join(dir, `${dbs++}.db`);
  const owner = cli(db, 'person', 'add', 'one', '--admin');
  const member = cli(db, 'person', 'add', 'two');
  const s = await serve(db, 0, { ...ENV, ...env });
  const url = `http://127.0.0.1:${s.port}`;
  const post = async (path: string, key: string | null, body: unknown) => {
    const res = await fetch(url + path, { method: 'POST', headers: key ? { authorization: `Bearer ${key}` } : {}, body: JSON.stringify(body) });
    return { status: res.status, body: (await res.json().catch(() => null)) as Record<string, unknown> };
  };
  const join1 = async (person: string) => (await post('/v1/register', null, { code: cli(db, 'code', person), name: 'd' })).body['key'] as string;
  const part = async (key: string, at: { group: string; id: string }, n: number | string, body: Buffer, hash = sha(body)) => {
    const res = await fetch(`${url}/v1/files/part`, { method: 'POST', headers: partHeaders(key, at, n, hash), body: new Uint8Array(body) });
    return res.status;
  };
  const get = (key: string | null, at: { group: string; id: string }, hash: string, more: Record<string, string> = {}, method = 'GET') =>
    fetch(`${url}/v1/files/get`, {
      method, headers: { ...(key ? { authorization: `Bearer ${key}` } : {}), 'x-group': at.group, 'x-file': at.id, 'x-hash': hash, ...more },
    });
  /** 1つ送って、件に使う */
  const upload = async (key: string, at: { group: string; id: string }, all: Buffer): Promise<void> => {
    assert.equal((await post('/v1/files/begin', key, { ...at, size: all.length, hash: null, lost: null })).status, 200);
    for (const [n, piece] of pieces(all).entries()) assert.equal(await part(key, at, n, piece), 200);
    assert.equal((await post('/v1/files/finish', key, { ...at, hash: hashOf(all) })).status, 200);
  };
  const sync = async (key: string, ...ops: object[]) => {
    const base = { at: Date.now(), base: 0, baseVer: null };
    const r = await post('/v1/sync', key, { token: null, tab: null, now: Date.now(), ops: ops.map((o) => ({ ...base, ...o })) });
    return (r.body['results'] as { status: string }[]).map((x) => x.status);
  };
  const group = `${owner}.${'a'.repeat(32)}`;
  return { ...s, db, url, owner, member, post, join: join1, part, get, upload, sync, group, files: join(dir, `${dbs - 1}.files`) };
}
const partHeaders = (key: string, at: { group: string; id: string }, n: number | string, hash: string) => ({
  authorization: `Bearer ${key}`, 'x-group': at.group, 'x-file': at.id, 'x-part': String(n), 'x-hash': hash,
});
const id = (n: number) => String(n).padStart(32, '0');

test('受け取りは、途中からと一部だけができ、変な範囲でも落ちない。ブラウザが開かない返し方をする', async () => {
  const s = await start();
  const key = await s.join(s.owner);
  const all = randomBytes(PART + 1000);
  const at = { group: s.group, id: id(1) };
  const hash = hashOf(all);
  await s.sync(key, { uid: 'g', kind: 'group', group: s.group, service: 'things' });
  await s.upload(key, at, all);
  assert.equal((await s.get(key, at, hash)).status, 404); // 使う版がなければ、見えない
  const file = { ...at, id: id(2) };
  await s.upload(key, file, Buffer.alloc(0));
  assert.deepEqual(await s.sync(key, { uid: 'p', kind: 'put', group: s.group, id: 'x', scope: 'private', data: 1, files: [at.id, file.id] }), ['ok']);

  const whole = await s.get(key, at, hash);
  assert.equal(whole.status, 200);
  assert.ok(Buffer.from(await whole.arrayBuffer()).equals(all));
  const h = Object.fromEntries(whole.headers);
  assert.deepEqual(
    [h['content-type'], h['content-disposition'], h['x-content-type-options'], h['cache-control'], h['content-length'], h['accept-ranges']],
    ['application/octet-stream', 'attachment', 'nosniff', 'no-store', String(all.length), 'bytes'],
  );
  assert.match(h['content-security-policy']!, /sandbox/);
  const size = all.length;
  for (const [range, from, to] of [
    ['bytes=0-0', 0, 1], ['bytes=5-', 5, size], [`bytes=${PART - 1}-${PART}`, PART - 1, PART + 1], ['bytes=-7', size - 7, size],
    [`bytes=${size - 1}-99999999999999999999`, size - 1, size],
  ] as const) {
    const r = await s.get(key, at, hash, { range });
    assert.deepEqual([r.status, r.headers.get('content-range')], [206, `bytes ${from}-${to - 1}/${size}`], range);
    assert.ok(Buffer.from(await r.arrayBuffer()).equals(all.subarray(from, to)), range);
  }
  for (const range of ['bytes=9-5', 'bytes=0-1,4-5', 'lines=1-2', 'bytes=x-', 'bytes', '', 'bytes=-']) {
    const r = await s.get(key, at, hash, { range });
    assert.deepEqual([r.status, (await r.arrayBuffer()).byteLength], [200, size], range);
  }
  for (const range of [`bytes=${size}-`, 'bytes=99999999999999999999-', 'bytes=-0']) {
    const r = await s.get(key, at, hash, { range });
    assert.deepEqual([r.status, r.headers.get('content-range'), await r.text()], [416, `bytes */${size}`, ''], range);
  }
  assert.equal((await s.get(key, at, hash, { range: 'bytes=0-0', 'if-range': `"${hash}"` })).status, 206);
  const changed = await s.get(key, at, hash, { range: 'bytes=0-0', 'if-range': '"other"' });
  assert.deepEqual([changed.status, (await changed.arrayBuffer()).byteLength], [200, size]);
  const empty = await s.get(key, file, hashOf(Buffer.alloc(0)));
  assert.deepEqual([empty.status, empty.headers.get('content-length'), await empty.text()], [200, '0', '']);

  // 登録のない相手には、いつもの返事だけ。ほかの人や、変な ID には、ないのと同じ返事
  const nobody = await s.get(null, at, hash);
  assert.deepEqual([nobody.status, await nobody.text()], [401, '{"error":"unauthorized"}']);
  const other = await s.join(s.member);
  const want = await (await s.get(other, { ...at, id: id(9) }, hash)).text();
  for (const [who, bad, h2] of [
    [other, at, hash], [key, at, sha('x')], [key, { ...at, id: '../../../0.db' }, hash], [key, { ...at, id: '..%2f..%2f0.db' }, hash],
    [key, { group: '../..', id: at.id }, hash], [key, at, '../'.repeat(10)],
  ] as const) {
    const r = await s.get(who, bad, h2);
    assert.deepEqual([r.status, await r.text()], [404, want]);
  }
  for (const method of ['HEAD', 'PUT', 'DELETE']) assert.equal((await s.get(key, at, hash, {}, method)).status, 404, method);
  assert.equal(await s.part(key, { ...at, id: '../../../../tmp/evil-evil-evil' }, 0, Buffer.from('x')), 400);
  for (const n of ['-1', '1.5', 'x', '']) assert.equal(await s.part(key, { ...at, id: id(3) }, n, Buffer.from('x')), 400, n);
  assert.deepEqual(readdirSync(s.files).sort(), ['part', 'whole']);
  const out = s.output();
  for (const word of [at.id, s.group, hash, key]) assert.ok(!out.includes(word));
  assert.ok(out.includes('"/v1/files/get"'));
  await kill(s.child, 'SIGTERM');
});

test('どこで強制終了しても、「預かった」と返したファイルは、必ず取り出せて中身が同じ。届いた部分は送り直さない', { timeout: 300_000 }, async () => {
  const s = await start();
  let { child } = s;
  const cloud = await Cloud.open({ url: s.url, store: new MemoryStore(), mergeMs: 0 });
  await cloud.register(cli(s.db, 'code', s.owner), 'writer');
  const g = await cloud.write((w) => w.createGroup('things', 'private'));
  await cloud.sync();
  const kept = new Map<string, Buffer>();
  const accepted = new Set<string>();
  const inspect = side(s.db);
  // 止める前に預かり終わる数は、機械とディスクの速さで変わる。十分な数になるまで、止めるまでの間を延ばしながら続ける
  for (let round = 0; round < 16 || (accepted.size <= 10 && round < 48); round++) {
    const dead = wait(4 + round * 11).then(() => kill(child, 'SIGKILL'));
    let alive = true;
    void dead.then(() => (alive = false));
    while (alive) {
      // 部分1つと、2つにまたがるものを混ぜる
      const body = randomBytes(round % 4 === 3 ? PART + 10 : 1 + Math.floor(Math.random() * 20_000));
      const file = await cloud.addFile(g, new Blob([body]));
      kept.set(file, body);
      await cloud.write((w) => w.put(g, file, 'x', [file]));
      await cloud.sendFiles();
      for (const f of await cloud.files(g)) if (f.state === 'here') accepted.add(f.id);
    }
    await dead;
    const parts = () => inspect.all<{ name: string; size: number; n: number }>('SELECT name, size, count(*) AS n FROM files JOIN parts ON file = files.n GROUP BY files.n');
    const before = parts();
    ({ child } = await serve(s.db, s.port, ENV));
    const left = new Map(parts().map((p) => [p.name, p.n]));
    for (const p of before) {
      if ((left.get(p.name) ?? 0) >= p.n) continue;
      // 全部届いて名前を変えたあと、記録する前に止まった。中身は丸ごと残っているので、送り直さなくてよい
      assert.ok(p.n === Math.ceil(p.size / PART) && inspect.get('SELECT 1 FROM strays WHERE whole = 1 AND due = 0 AND size = ?', p.size), '届いた部分を忘れた');
    }
    const check = await Cloud.open({ url: s.url, store: new MemoryStore() });
    await check.register(cli(s.db, 'code', s.owner), 'checker');
    assert.equal(await check.sync(), 'ok');
    for (const i of await check.items('things')) {
      assert.equal(i.files![0]!.missing, false);
      assert.ok(Buffer.from(await (await check.openFile(g, i.id)).arrayBuffer()).equals(kept.get(i.id)!));
    }
    // 件に使う前に止まった分も、預かったと返したなら残っている
    const done = new Set(inspect.all<{ id: string }>('SELECT id FROM files WHERE done = 1').map((f) => f.id));
    for (const f of accepted) assert.ok(done.has(f), '預かったのに、ない');
  }
  assert.equal(await cloud.sendFiles(), 'ok');
  // 預かった直後、使う件を送る前に止まっていると、送るファイルはもうなく、sendFiles は同期しない。件は、次の同期で送られる
  assert.equal(await cloud.sync(), 'ok');
  assert.equal(await cloud.pendingCount(), 0);
  assert.ok(accepted.size > 10);
  const { used } = await cloud.fileUsage();
  assert.equal(used, [...kept.values()].reduce((n, b) => n + b.length, 0));
  const whole = readdirSync(join(s.files, 'whole')).map((n) => statSync(join(s.files, 'whole', n)).size);
  assert.equal(whole.reduce((a, b) => a + b, 0), used);
  assert.deepEqual(readdirSync(join(s.files, 'part')), []);
  await kill(child, 'SIGTERM');
});

test('名前を変えたあと、記録する前に止まっても、送り直さずに預かれて、使っている量は2重にならない', async () => {
  for (const how of ['尋ねる', '終わらせる'] as const) {
    const s = await start();
    const key = await s.join(s.owner);
    await s.sync(key, { uid: 'g', kind: 'group', group: s.group, service: 'things' });
    const [at, all] = [{ group: s.group, id: id(1) }, randomBytes(PART + 10)];
    const hash = hashOf(all);
    const begin = { ...at, size: all.length, hash, lost: null };
    assert.equal((await s.post('/v1/files/begin', key, begin)).status, 200);
    for (const [n, piece] of pieces(all).entries()) assert.equal(await s.part(key, at, n, piece), 200);
    await kill(s.child, 'SIGKILL');
    // ここまでで止まったのと同じ形にする：ディスクの名前だけが、もう変わっている
    const [part] = readdirSync(join(s.files, 'part')) as [string];
    renameSync(join(s.files, 'part', part), join(s.files, 'whole', sha(`${s.group}\n${s.owner}\n${at.id}\n${all.length}\n${hash}`).slice(0, 32)));

    const { child } = await serve(s.db, Number(new URL(s.url).port), ENV);
    const r = how === '尋ねる' ? await s.post('/v1/files/begin', key, begin) : await s.post('/v1/files/finish', key, { ...at, hash });
    if (how === '尋ねる') assert.deepEqual([r.status, r.body], [200, { done: true, have: [] }]);
    else assert.deepEqual([r.status, r.body], [409, { error: 'incomplete' }]); // 端末は、このあと尋ね直す
    if (how === '終わらせる') assert.equal((await s.post('/v1/files/begin', key, begin)).body['done'], true);
    assert.equal((await s.post('/v1/files/usage', key, {})).body['used'], all.length, how);
    assert.deepEqual(side(s.db).all('SELECT * FROM strays'), []);
    // 中身は、そのまま残っている
    assert.deepEqual(await s.sync(key, { uid: 'p', kind: 'put', group: s.group, id: 'x', scope: 'private', data: 1, files: [at.id] }), ['ok']);
    assert.ok(Buffer.from(await (await s.get(key, at, hash)).arrayBuffer()).equals(all));
    await kill(child, 'SIGTERM');
  }
});

/** 本文を、こちらの好きな速さで送る */
function slowly(s: { port: number }, headers: Record<string, string | number>, path = '/v1/files/part') {
  const req = request({ host: '127.0.0.1', port: s.port, path, method: 'POST', headers });
  const done = new Promise<number>((resolve) => {
    req.on('response', (res: IncomingMessage) => {
      res.resume();
      resolve(res.statusCode!);
    });
    req.on('error', () => resolve(0));
  });
  return { req, done };
}

test('同じ部分を同時に送っても壊れない。止まった接続を待たず、あとから来たほうが続ける', async () => {
  const s = await start();
  const key = await s.join(s.owner);
  await s.sync(key, { uid: 'g', kind: 'group', group: s.group, service: 'things' });
  const all = randomBytes(PART * 2);
  const at = { group: s.group, id: id(1) };
  const [first, second] = pieces(all) as [Buffer, Buffer];
  await s.post('/v1/files/begin', key, { ...at, size: all.length, hash: null, lost: null });
  const stuck = slowly(s, { ...partHeaders(key, at, 0, sha(first)), 'content-length': PART });
  stuck.req.write(randomBytes(PART / 2)); // 途中まで、違う中身を書いて止まる
  await wait(200);
  assert.equal(await s.part(key, at, 0, first), 200);
  stuck.req.write(randomBytes(PART / 4)); // 譲ったあとに、続きを書こうとする
  assert.ok([409, 0].includes(await stuck.done));
  const race = await Promise.all(Array.from({ length: 6 }, () => s.part(key, at, 1, second)));
  assert.ok(race.includes(200) && race.every((r) => r === 200 || r === 409), race.join());
  assert.equal((await s.post('/v1/files/finish', key, { ...at, hash: hashOf(all) })).status, 200);
  await s.sync(key, { uid: 'p', kind: 'put', group: s.group, id: 'x', scope: 'private', data: 1, files: [at.id] });
  assert.ok(Buffer.from(await (await s.get(key, at, hashOf(all))).arrayBuffer()).equals(all));
  await kill(s.child, 'SIGTERM');
});

test('ディスクに書けなくなっても、同期と、預かったものは続けられ、書けるようになれば続きから送れる', async () => {
  const s = await start({ EISCLOUD_FILES_GB: '0.00001' }); // 10,000 バイト
  const key = await s.join(s.owner);
  await s.sync(key, { uid: 'g', kind: 'group', group: s.group, service: 'things' });
  const [a, b] = [randomBytes(6000), randomBytes(4000)];
  await s.upload(key, { group: s.group, id: id(1) }, a);
  await s.sync(key, { uid: 'p', kind: 'put', group: s.group, id: 'x', scope: 'private', data: 1, files: [id(1)] });
  const begin = (n: number, size: number) => s.post('/v1/files/begin', key, { group: s.group, id: id(n), size, hash: null, lost: null }).then((r) => r.status);
  assert.deepEqual(await Promise.all([begin(2, 4001), begin(3, 4001)]), [507, 507]);
  // 同時に始めても、入る分だけ
  assert.deepEqual((await Promise.all(Array.from({ length: 8 }, (_, i) => begin(10 + i, 1000)))).sort(), [200, 200, 200, 200, 507, 507, 507, 507]);
  await Promise.all(Array.from({ length: 8 }, (_, i) => s.post('/v1/files/cancel', key, { group: s.group, id: id(10 + i) })));
  assert.deepEqual((await s.post('/v1/files/usage', key, {})).body, { used: 6000, limit: 10_000 });

  assert.equal(await begin(2, 4000), 200);
  chmodSync(join(s.files, 'part'), 0o500);
  assert.equal(await s.part(key, { group: s.group, id: id(2) }, 0, b), 500);
  assert.deepEqual(await s.sync(key, { uid: 'q', kind: 'put', group: s.group, id: 'y', scope: 'private', data: 2 }), ['ok']);
  assert.ok(Buffer.from(await (await s.get(key, { group: s.group, id: id(1) }, hashOf(a))).arrayBuffer()).equals(a));
  chmodSync(join(s.files, 'part'), 0o700);
  assert.equal(await s.part(key, { group: s.group, id: id(2) }, 0, b), 200);
  chmodSync(join(s.files, 'whole'), 0o500);
  const finish = () => s.post('/v1/files/finish', key, { group: s.group, id: id(2), hash: hashOf(b) }).then((r) => r.status);
  assert.equal(await finish(), 500);
  assert.deepEqual(await s.sync(key, { uid: 'r', kind: 'put', group: s.group, id: 'z', scope: 'private', data: 1, files: [id(2)] }), ['no_file']);
  chmodSync(join(s.files, 'whole'), 0o700);
  assert.equal(await finish(), 200);
  assert.match(s.output(), /"kind":"disk:PermissionDenied"/);
  await kill(s.child, 'SIGTERM');
});

const rss = (pid: number) => Number(/VmRSS:\s+(\d+)/.exec(readFileSync(`/proc/${pid}/status`, 'utf8'))![1]) / 1024;

test('遅いだけの相手とは続け、止まった相手とは切る。返事を読まない相手がいても、メモリを使い続けない', { timeout: 100_000 }, async () => {
  const s = await start();
  const key = await s.join(s.owner);
  const lazy = await s.join(s.member); // 読まない端末
  await s.sync(key, { uid: 'g', kind: 'group', group: s.group, service: 'things' });
  const big = 'x'.repeat(250_000);
  const theirs = `${s.member}.${'b'.repeat(32)}`;
  await s.sync(lazy, { uid: 'g', kind: 'group', group: theirs, service: 'things' });
  await s.sync(lazy, { uid: 'b', kind: 'put', group: theirs, id: 'big', scope: 'private', data: big });
  const all = randomBytes(PART);
  const at = { group: s.group, id: id(1) };
  await s.upload(key, at, all);
  await s.sync(key, { uid: 'p', kind: 'put', group: s.group, id: 'x', scope: 'private', data: 1, files: [at.id] });

  const slowUpload = async () => {
    const piece = randomBytes(80);
    const file = { group: s.group, id: id(2) };
    await s.post('/v1/files/begin', key, { ...file, size: piece.length, hash: null, lost: null });
    const { req, done } = slowly(s, { ...partHeaders(key, file, 0, sha(piece)), 'content-length': piece.length });
    for (let i = 0; i < piece.length; i += 10) {
      req.write(piece.subarray(i, i + 10));
      await wait(4500); // 全部で36秒
    }
    req.end();
    assert.equal(await done, 200);
  };
  const silentUpload = async (path: string) => {
    const file = { group: s.group, id: id(3) };
    await s.post('/v1/files/begin', key, { ...file, size: 100, hash: null, lost: null });
    const { req, done } = slowly(s, { ...partHeaders(key, file, 0, sha('x')), 'content-length': 100 }, path);
    req.write('{');
    const started = Date.now();
    assert.equal(await done, 408);
    assert.ok(Date.now() - started > 25_000);
    req.destroy();
  };
  const closed = (c: Socket) => new Promise<number>((done) => {
    const started = Date.now();
    c.on('error', () => undefined);
    c.on('close', () => done(Date.now() - started));
  });
  /** 頼むだけで、返事を少しも読まない */
  const lazies: Socket[] = [];
  const unread = (raw: string): void => {
    const c = connect(s.port, '127.0.0.1', () => c.write(raw));
    c.on('error', () => undefined);
    c.pause();
    lazies.push(c);
  };
  /** サーバーが持っている接続の数。読まない側からは、切られたことが見えない */
  const connections = (): number => {
    const fds = `/proc/${s.child.pid}/fd`;
    return readdirSync(fds).filter((n) => {
      try {
        return readlinkSync(join(fds, n)).startsWith('socket:');
      } catch {
        return false;
      }
    }).length;
  };
  const ops = Array.from({ length: LIMITS.opsPerRequest }, (_, i) => ({ uid: `d${i}`, kind: 'delete', group: theirs, id: 'big', at: 0, base: 0, baseVer: 'none' }));
  const body = JSON.stringify({ token: null, tab: 'other', now: Date.now(), ops });
  const greedy = `POST /v1/sync HTTP/1.1\r\nhost: x\r\nauthorization: Bearer ${lazy}\r\ncontent-length: ${body.length}\r\n\r\n${body}`;
  const download = `GET /v1/files/get HTTP/1.1\r\nhost: x\r\nauthorization: Bearer ${key}\r\nx-group: ${at.group}\r\nx-file: ${at.id}\r\nx-hash: ${hashOf(all)}\r\n\r\n`;
  const slowRead = async () => {
    const c = connect(s.port, '127.0.0.1', () => c.write(download));
    let got = 0;
    c.on('data', (d) => (got += d.length));
    const gone = closed(c);
    for (let i = 0; i < 9; i++) {
      c.pause();
      await wait(4000);
      c.resume();
      await wait(3);
    }
    c.resume();
    while (got < all.length) await Promise.race([wait(50), gone.then(() => assert.fail('遅いだけの相手を切った'))]);
    c.destroy();
  };
  const before = rss(s.child.pid!);
  const waiting = [
    slowUpload(), silentUpload('/v1/files/part'), silentUpload('/v1/sync'), slowRead(),
  ];
  for (let i = 0; i < 70; i++) unread(i < 60 ? greedy : download);
  let most = 0;
  for (let i = 0; i < 20; i++) {
    await wait(500);
    most = Math.max(most, rss(s.child.pid!));
    // ほかの端末は、待たされない
    const started = Date.now();
    assert.equal((await s.post('/v1/sync', key, { token: null, tab: null, now: 0, ops: [] })).status, 200);
    assert.ok(Date.now() - started < 1000);
  }
  const held = connections();
  assert.ok(most - before < 45, `${before} MB から ${most} MB に増えた`);
  await Promise.all(waiting);
  const left = connections();
  assert.ok(held > 12 && left < 8, `${held} 本の接続が、${left} 本になった`);
  for (const c of lazies) c.destroy();
  await kill(s.child, 'SIGTERM');
});

test('渡している途中で「自分だけ」に戻したら、残りは渡さない', async () => {
  const s = await start();
  const [key, other] = [await s.join(s.owner), await s.join(s.member)];
  await s.sync(key, { uid: 'g', kind: 'group', group: s.group, service: 'things' });
  const all = randomBytes(PART * 8);
  const at = { group: s.group, id: id(1) };
  await s.upload(key, at, all);
  const share = { kind: 'share', group: s.group, seen: null, shown: ['p'], cancels: [], base: Number.MAX_SAFE_INTEGER };
  assert.deepEqual(
    await s.sync(key, { uid: 'p', kind: 'put', group: s.group, id: 'x', scope: 'private', data: 1, files: [at.id] }, { ...share, uid: 's1', scope: 'family' }),
    ['ok', 'ok'],
  );
  const res = await s.get(other, at, hashOf(all));
  assert.equal(res.status, 200);
  const reader = res.body!.getReader();
  let got = (await reader.read()).value!.length;
  assert.deepEqual(await s.sync(key, { ...share, uid: 's2', scope: 'private', shown: [] }), ['ok']);
  await assert.rejects(async () => {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return;
      got += value.length;
    }
  });
  assert.ok(got < all.length - PART, String(got));
  assert.equal((await s.get(other, at, hashOf(all))).status, 404);
  await kill(s.child, 'SIGTERM');
});

test('本文の最後を残して止める人がいても、ほかの人の同期とファイルは待たされない', { timeout: 60_000 }, async () => {
  const s = await start();
  const key = await s.join(s.owner);
  await s.sync(key, { uid: 'g', kind: 'group', group: s.group, service: 'things' });
  const theirs = `${s.member}.${'b'.repeat(32)}`;
  const stuck: Socket[] = [];
  const statuses: string[] = [];
  const hold = (head: string, size: number): void => {
    const c = connect(s.port, '127.0.0.1', () => {
      c.write(`${head}content-length: ${size}\r\n\r\n`);
      c.write(Buffer.alloc(size - 3, 32));
    });
    c.on('error', () => undefined);
    c.on('data', (d) => statuses.push(d.toString().slice(9, 12)));
    stuck.push(c);
  };
  for (let d = 0; d < 4; d++) {
    const bad = await s.join(s.member);
    if (d === 0) await s.sync(bad, { uid: 'g', kind: 'group', group: theirs, service: 'things' });
    const file = { group: theirs, id: id(50 + d) };
    await s.post('/v1/files/begin', bad, { ...file, size: 1000, hash: null, lost: null });
    const auth = `host: x\r\nauthorization: Bearer ${bad}\r\n`;
    // 大きい本文と、小さい本文と、ファイルの部分
    for (let i = 0; i < 3; i++) hold(`POST /v1/sync HTTP/1.1\r\n${auth}`, 2 * 1024 * 1024);
    for (let i = 0; i < 3; i++) hold(`POST /v1/sync HTTP/1.1\r\n${auth}`, 60_000);
    const more = Object.entries(partHeaders(bad, file, 0, sha('x'))).slice(1).map(([k, v]) => `${k}: ${v}\r\n`).join('');
    for (let i = 0; i < 2; i++) hold(`POST /v1/files/part HTTP/1.1\r\n${auth}${more}`, 1000);
  }
  await wait(1000);
  assert.ok(stuck.filter((c) => !c.destroyed).length > 8, 'つながったまま止まっている接続がない');
  assert.ok(rss(s.child.pid!) < 45);
  const all = randomBytes(PART + 10);
  for (let i = 0; i < 5; i++) {
    const started = Date.now();
    assert.deepEqual(await s.sync(key, { uid: `s${i}`, kind: 'put', group: s.group, id: `s${i}`, scope: 'private', data: i }), ['ok']);
    assert.deepEqual(await s.sync(key, { uid: `b${i}`, kind: 'put', group: s.group, id: `b${i}`, scope: 'private', data: 'x'.repeat(200_000) }), ['ok']);
    await s.upload(key, { group: s.group, id: id(i) }, all);
    assert.ok(Date.now() - started < 2000);
    await wait(200);
  }
  // 断られるのは、止めている本人だけ
  assert.ok(statuses.length > 0 && statuses.every((x) => x === '503'), statuses.join());
  for (const c of stuck) c.destroy();
  await kill(s.child, 'SIGTERM');
});

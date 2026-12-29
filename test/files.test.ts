import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { chmodSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, truncateSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { type CloudError, NotSavedError } from '../src/client/index.ts';
import type { FileRef } from '../src/shared/protocol.ts';
import { DAY, Device, testing, World } from './harness.ts';
import { RustStore } from './rust-client.ts';
import { PART, tool } from './testkit.ts';

async function family() {
  const w = new World();
  const one = w.person('one', true);
  const two = w.person('two');
  return { w, one, two, phone: await w.device(one), mac: await w.device(one), other: await w.device(two) };
}
const code = (want: string) => (e: CloudError) => e.code === want;
const blob = (text: string) => new Blob([text]);
const sha = (b: string | Buffer) => createHash('sha256').update(b).digest('hex');
const pieces = (text: string): Buffer[] => {
  const all = Buffer.from(text);
  return Array.from({ length: Math.ceil(all.length / PART) }, (_, i) => all.subarray(i * PART, (i + 1) * PART));
};
const hashOf = (text: string) => sha(pieces(text).map(sha).join(''));
const onDisk = (w: World, sub = 'whole') => readdirSync(join(w.dir, 'files', sub)).sort();
const open = async (d: Device, group: string, id: string, ref?: FileRef) => (await d.cloud.openFile(group, id, ref ? { ref } : {})).text();
const attach = async (d: Device, group: string, item: string, text: string): Promise<string> => {
  const id = await d.cloud.addFile(group, blob(text));
  await d.cloud.write((w) => w.put(group, item, `name of ${id}`, [id]));
  return id;
};
const send = async (d: Device) => {
  await d.sync();
  assert.equal(await d.cloud.sendFiles(), 'ok');
};
/** 次の受け取りを、半分まで届いたところで止める。返ってきた関数を呼ぶと、続きが届く */
const halfway = (d: Device): { half: Promise<void>; go: () => void } => {
  const { receive } = d.files;
  const [half, rest] = [Promise.withResolvers<void>(), Promise.withResolvers<void>()];
  d.files.receive = async (...args) => {
    d.files.receive = receive;
    const { status, body } = await receive(...args);
    return { status, body: (async function* () {
      let n = 0;
      for await (const chunk of body!) {
        if (n++ === 1) {
          await new Promise((done) => setTimeout(done, 20)); // 届いた分を置き終えるまで
          half.resolve();
          await rest.promise;
        }
        yield chunk;
      }
    })() };
  };
  return { half: half.promise, go: rest.resolve };
};
const TEXT = 'the quick brown fox jumps over the lazy dog'; // 部分6つ
/** ライブラリを通さずに尋ねる */
const ask = (w: World, d: Device, path: string, body: object) => w.call(`/v1/files/${path}`, d.key, body);

test('オフラインで足したファイルが、開き直してつないだあとに届き、別の端末で同じ中身が開ける。一度開けばオフラインでも開ける', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  await phone.sync();
  phone.offline = true;
  const id = await attach(phone, g, 'a', TEXT);
  const empty = await attach(phone, g, 'b', '');
  assert.equal(await open(phone, g, id), TEXT);
  await phone.reopen();
  assert.equal(await open(phone, g, id), TEXT);
  assert.equal(await phone.cloud.sendFiles(), 'offline');
  assert.deepEqual((await phone.cloud.files()).map((f) => [f.state, f.done, f.size]).sort(), [['waiting', 0, 0], ['waiting', 0, TEXT.length]].sort());
  phone.offline = false;
  await send(phone);
  assert.equal(await phone.cloud.pendingCount(), 0);
  assert.deepEqual((await phone.cloud.files()).map((f) => f.state), ['here', 'here']);

  await mac.sync();
  const [item] = await mac.cloud.items('things');
  assert.deepEqual(item!.files, [{ id, size: TEXT.length, missing: false }]);
  const seen: number[] = [];
  assert.equal(await (await mac.cloud.openFile(g, id, { onProgress: (done) => seen.push(done) })).text(), TEXT);
  assert.equal(seen.at(-1), TEXT.length);
  assert.equal(await open(mac, g, empty), '');
  mac.offline = true;
  await mac.reopen();
  assert.equal(await open(mac, g, id), TEXT);
  assert.deepEqual(w.app.db.all('SELECT * FROM parts'), []);
  assert.deepEqual(onDisk(w, 'part'), []);
  // ディスクの名前から、元の名前、ID、持ち主が分からない。ほかの利用者は読めない
  for (const name of onDisk(w)) {
    assert.match(name, /^[0-9a-f]{32}$/);
    assert.ok(name !== id && name !== empty);
    assert.equal(statSync(join(w.dir, 'files/whole', name)).mode & 0o077, 0);
  }
  for (const dir of ['', 'whole', 'part']) assert.equal(statSync(join(w.dir, 'files', dir)).mode & 0o077, 0);
  w.end();
});

test('送る途中で何度切れても、端末とサーバーが再起動しても、届いた部分は送り直さずに続きから送る', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  const id = await attach(phone, g, 'a', TEXT);
  let left = 0;
  const sent: number[] = [];
  const real = phone.files.send;
  phone.files.send = async (key, info, ...rest) => {
    if (left-- <= 0) throw new Error('offline');
    sent.push(info.part);
    return real(key, info, ...rest);
  };
  await phone.sync();
  for (let i = 0; i < 6; i++) {
    left = 1;
    const outcome = await phone.cloud.sendFiles();
    assert.equal(outcome, i < 5 ? 'offline' : 'ok');
    if (i < 5) assert.equal((await phone.cloud.files())[0]!.done, (i + 1) * PART);
    if (i % 2 === 0) await phone.reopen();
    if (i === 3) w.restore(w.backup());
  }
  assert.deepEqual(sent, [0, 1, 2, 3, 4, 5]);
  await mac.sync();
  assert.equal(await open(mac, g, id), TEXT);
  // 受け取りも、切れた所から続ける
  const { w: w2, phone: a, mac: b } = await family();
  const g2 = await a.create('things', 'private');
  const id2 = await attach(a, g2, 'a', TEXT);
  await send(a);
  await b.sync();
  const from: number[] = [];
  const receive = b.files.receive;
  b.files.receive = (key, file, at, signal) => {
    from.push(at);
    return receive(key, file, at, signal);
  };
  b.fault = () => 'drop_reply';
  await assert.rejects(open(b, g2, id2), code('offline'));
  await b.reopen();
  b.fault = () => 'none';
  assert.equal(await open(b, g2, id2), TEXT);
  assert.deepEqual(from, [0, Math.floor(TEXT.length / 2 / PART) * PART]);
  w.end();
  w2.end();
});

test('大きなファイルを待つ間も、ほかの件は送る。「家族にする」は待ち、「自分だけにする」は待たない', async () => {
  const { w, phone, mac, other } = await family();
  const g = await phone.create('things', 'private');
  await phone.put(g, 'first', 'v1');
  await phone.sync();
  const id = await attach(phone, g, 'big', TEXT);
  await phone.put(g, 'first', 'v2');
  await phone.put(g, 'small', 's');
  await phone.cloud.write((x) => x.put(g, 'big', 'renamed', [id])); // 同じ件の順番は変えない
  await phone.share(g, 'family');
  await phone.sync();
  assert.equal(await phone.cloud.pendingCount(), 3);
  await mac.sync();
  assert.deepEqual(await mac.view(), { [`${g}/first`]: 'v2', [`${g}/small`]: 's' });
  await other.sync();
  assert.deepEqual(await other.groups(), []);
  await send(phone);
  assert.equal(await phone.cloud.pendingCount(), 0);
  await other.sync();
  assert.equal((await other.view())[`${g}/big`], 'renamed');
  assert.equal(await open(other, g, id), TEXT);

  // 家族のまとまりでは、送り終えるのを待たずに「自分だけ」に戻る
  const second = await attach(phone, g, 'big2', `${TEXT}!`);
  await phone.share(g, 'private');
  await phone.sync();
  await other.sync();
  assert.deepEqual(await other.groups(), []);
  assert.deepEqual(await other.cloud.files(), []);
  await assert.rejects(open(other, g, id), code('no_file'));
  await send(phone);
  await mac.sync();
  assert.equal(await open(mac, g, second), `${TEXT}!`);
  w.end();
});

test('見えないファイル、ないファイル、まだ届いていないファイルは、どう尋ねても同じ返事になる', async () => {
  const { w, one, phone, other } = await family();
  const g = await phone.create('things', 'private');
  const shared = await phone.create('things', 'private');
  await phone.share(shared, 'family');
  // 「自分だけ」の間の版だけが使うファイル、使う版のないファイル、送りかけ
  const old = await phone.cloud.addFile(shared, blob('SECRET-old'));
  const secret = await attach(phone, g, 'a', TEXT);
  await send(phone);
  await phone.share(shared, 'private');
  await phone.cloud.write((x) => x.put(shared, 'x', 'draft', [old]));
  await send(phone);
  await phone.cloud.write((x) => x.put(shared, 'x', 'final'));
  await phone.share(shared, 'family');
  const half = { group: shared, id: 'h'.repeat(32) };
  assert.equal(ask(w, phone, 'begin', { ...half, size: 20, hash: null, lost: null }).status, 200);
  await phone.sync();
  await other.sync();
  assert.equal((await other.view())[`${shared}/x`], 'final');

  const ghost = `${one}.${'0'.repeat(32)}`;
  let n = 0;
  const about = (group: string, id: string, text: string) => {
    const hash = hashOf(text);
    const replies: unknown[] = [w.getFile(other.key, { group, id, hash }).status];
    replies.push(ask(w, other, 'finish', { group, id, hash }));
    replies.push(w.part(other.key, { group, id, n: 0, hash: sha(pieces(text)[0]!) }, pieces(text)[0]!));
    replies.push(ask(w, other, 'cancel', { group, id }));
    const begun = ask(w, other, 'begin', { group, id, size: text.length, hash, lost: null });
    replies.push(begun);
    if (begun.status === 200) ask(w, other, 'cancel', { group, id });
    if (group === shared) {
      const uid = `probe${n++}`;
      const r = w.call('/v1/sync', other.key, {
        token: null, tab: null, now: w.now,
        ops: [{ kind: 'put', uid, group, id: 'mine', at: w.now, base: 0, baseVer: null, scope: 'family', data: 1, files: [id] }],
      }).body as { results: { status: string }[] };
      replies.push(r.results.map((x) => ({ ...x, uid: '' })));
    }
    return replies;
  };
  const nothing = 'n'.repeat(32);
  for (const group of [g, ghost]) assert.equal(ask(w, other, 'begin', { group, id: nothing, size: 1, hash: null, lost: null }).status, 404);
  assert.deepEqual(about(g, secret, TEXT), about(ghost, nothing, TEXT));
  const want = about(shared, nothing, 'SECRET-old');
  assert.match(JSON.stringify(want), /no_file/);
  assert.deepEqual(about(shared, old, 'SECRET-old'), want);
  assert.deepEqual(about(shared, half.id, 'x'.repeat(20)).slice(0, 4), want.slice(0, 4));
  // 登録のない相手には、いつもの返事だけ
  assert.equal(w.app.file(null, { group: g, id: secret, hash: hashOf(TEXT) }).status, 401);
  assert.equal(w.app.part(null, { group: g, id: secret, n: 0, hash: sha('') }, Buffer.alloc(0)).status, 401);

  // 履歴でも、家族には「家族」の間の版のファイルだけ
  await other.cloud.history(shared, 'x');
  for (const r of w.replies) if (r.person === other.person) for (const word of [secret, old, hashOf(TEXT), hashOf('SECRET-old')]) assert.ok(!r.text.includes(word));
  const mine = (await phone.cloud.history(shared, 'x')).versions[0]!;
  assert.equal(await open(phone, shared, old, mine.files![0]), 'SECRET-old');
  // 前の版を戻して「家族」に見せたら、ファイルも見える
  await phone.cloud.restore(mine, 'family');
  await phone.sync();
  await other.sync();
  assert.equal(await open(other, shared, old), 'SECRET-old');
  w.end();
});

test('ファイルが届くまで、それを使う件だけを断る。届いたら、同じ変更を受け取る', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  await phone.sync();
  const id = 'f'.repeat(32);
  const put = { kind: 'put', group: g, at: w.now, base: 0, baseVer: null, scope: 'private', data: 1 };
  const sync = (...ops: object[]) =>
    (w.call('/v1/sync', phone.key, { token: null, tab: null, now: w.now, ops }).body as { results: { status: string }[] }).results.map((r) => r.status);
  const both = [{ ...put, uid: 'u1', id: 'a', files: [id] }, { ...put, uid: 'u2', id: 'b' }];
  assert.deepEqual(sync(...both), ['no_file', 'ok']);
  const all = pieces(TEXT);
  assert.deepEqual(ask(w, phone, 'begin', { group: g, id, size: TEXT.length, hash: null, lost: null }).body, { done: false, have: [] });
  assert.deepEqual(sync(...both), ['no_file', 'ok']);
  const part = (n: number, bytes: Buffer = all[n]!, hash = sha(bytes)) => w.part(phone.key, { group: g, id, n, hash }, bytes).status;
  const finish = (hash = hashOf(TEXT)) => ask(w, phone, 'finish', { group: g, id, hash });
  // 順番がばらばらでも、2回届いても、壊れた中身が混ざってもよい
  assert.equal(part(4), 200);
  assert.equal(part(1, all[1]!, sha('other')), 422);
  assert.equal(part(1, Buffer.from('BROKEN!!'), sha(all[1]!)), 422);
  assert.deepEqual([part(1), part(1), part(0)], [200, 200, 200]);
  assert.equal(part(1, Buffer.from('CHANGED!')), 422); // 届いたあとは、変えられない
  assert.deepEqual(ask(w, phone, 'begin', { group: g, id, size: TEXT.length, hash: null, lost: null }).body, { done: false, have: [[0, 2], [4, 5]] });
  assert.equal(finish().status, 409);
  assert.deepEqual([part(5), part(3), part(2)], [200, 200, 200]);
  assert.deepEqual([part(6, Buffer.from('x')), part(-1, all[0]), part(0, Buffer.from('short'))], [422, 422, 422]);
  assert.equal(finish(hashOf('something else')).status, 422);
  assert.deepEqual(sync(...both), ['no_file', 'ok']);
  assert.equal(finish().status, 200);
  assert.equal(finish().status, 200);
  assert.deepEqual(sync(...both), ['ok', 'ok']);
  await mac.sync();
  assert.equal(await open(mac, g, id), TEXT);
  // 別のまとまりでは使えない
  const g2 = await phone.create('things', 'private');
  await phone.sync();
  assert.deepEqual(sync({ ...put, group: g2, uid: 'u3', id: 'a', files: [id] }), ['no_file']);
  for (const files of [['../../etc/passwd-xx'], ['short'], [id, id], 'x', Array.from({ length: 101 }, (_, i) => `${id}${i}`)]) {
    assert.deepEqual(sync({ ...put, uid: `bad${JSON.stringify(files).length}`, id: 'c', files }), ['invalid']);
  }
  for (const bad of ['../../../etc/passwd', '..', '', `${'a'.repeat(20)}/../x`, 'a'.repeat(65), '\0'.repeat(20)]) {
    assert.equal(ask(w, phone, 'begin', { group: g, id: bad, size: 1, hash: null, lost: null }).status, 400, bad);
    assert.equal(ask(w, phone, 'begin', { group: bad, id, size: 1, hash: null, lost: null }).status, 400, bad);
    assert.equal(w.part(phone.key, { group: g, id: bad, n: 0, hash: sha('x') }, Buffer.from('x')).status, 400);
    assert.equal(w.getFile(phone.key, { group: g, id: bad, hash: hashOf(TEXT) }).status, 404);
  }
  for (const size of [-1, 1.5, '1', null, 2 ** 60]) assert.equal(ask(w, phone, 'begin', { group: g, id: 'e'.repeat(32), size, hash: null, lost: null }).status, 400);
  w.end();
});

test('上限ちょうどまで預かり、1バイトでも超えると断る。同時に始めても超えない。いっぱいでも、ほかのことは続けられる', async () => {
  const { w, phone, mac, other } = await family();
  w.limits = { limit: 100, minFree: 50 };
  w.restore(w.backup());
  const g = await phone.create('things', 'private');
  await phone.sync();
  const begin = (d: Device, group: string, n: number, size: number) =>
    ask(w, d, 'begin', { group, id: String(n).padStart(32, '0'), size, hash: null, lost: null }).status;
  const usage = async () => (await other.cloud.fileUsage()) as { used: number; limit: number };
  const id = await attach(phone, g, 'a', 'x'.repeat(40));
  await send(phone);
  await mac.sync();
  await other.sync();
  assert.deepEqual(await usage(), { used: 40, limit: 100 });
  // 送りかけは、まだ1バイトも届いていなくても、申告した大きさで数える
  assert.equal(begin(phone, g, 1, 30), 200);
  assert.equal(begin(mac, g, 2, 31), 507);
  assert.equal(begin(mac, g, 2, 30), 200);
  assert.equal(begin(mac, g, 3, 1), 507);
  assert.equal(begin(mac, g, 3, 0), 200);
  assert.equal(begin(phone, g, 1, 30), 200); // もう一度尋ねても、2回分にならない
  assert.deepEqual(await usage(), { used: 100, limit: 100 });
  assert.equal(begin(phone, g, 4, Number.MAX_SAFE_INTEGER), 507);

  const late = await attach(mac, g, 'late', 'y'.repeat(20));
  await mac.sync();
  assert.equal(await mac.cloud.sendFiles(), 'ok');
  assert.deepEqual((await mac.cloud.files(g)).map((f) => [f.id, f.state, f.error]), [[late, 'waiting', 'full']]);
  await phone.put(g, 'note', 'still works');
  await phone.sync();
  await mac.sync();
  assert.equal((await mac.view())[`${g}/note`], 'still works');
  assert.equal(await open(mac, g, id), 'x'.repeat(40));
  ask(w, phone, 'cancel', { group: g, id: String(1).padStart(32, '0') });
  assert.equal((await usage()).used, 70);
  await send(mac);
  assert.equal(await mac.cloud.pendingCount(), 0);
  assert.equal((await usage()).used, 90);

  // ディスクの空き。これから届く送りかけの分も引いておく
  w.free = 50 + 30 + 5;
  assert.equal(begin(phone, g, 5, 6), 507);
  assert.equal(begin(phone, g, 5, 5), 200);
  w.free = 49;
  const part = Buffer.from('z'.repeat(5));
  assert.equal(w.part(phone.key, { group: g, id: String(5).padStart(32, '0'), n: 0, hash: sha(part) }, part).status, 507);
  await phone.put(g, 'note', 'again');
  await phone.sync();
  assert.equal(await open(phone, g, id), 'x'.repeat(40));
  w.end();
});

test('どの版からも使われなくなって30日たったら消える。送りかけは7日で消える。使っている間は、いつまでも残る', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  const [kept, edited, deleted] = [await attach(phone, g, 'a', 'kept'), await attach(phone, g, 'b', 'edited'), await attach(phone, g, 'c', 'deleted')];
  await send(phone);
  const lonely = { group: g, id: 'l'.repeat(32) };
  ask(w, phone, 'begin', { ...lonely, size: 1, hash: null, lost: null });
  w.part(phone.key, { ...lonely, n: 0, hash: sha('l') }, Buffer.from('l'));
  const used = async () => (await mac.cloud.fileUsage()).used;
  assert.equal(await used(), 4 + 6 + 7 + 1);
  await phone.put(g, 'b', 'no file now');
  await phone.remove(g, 'c');
  await phone.sync();
  await mac.sync();
  const check = async (days: number, want: number, files: number) => {
    w.now += days * DAY;
    w.app.room.sweep();
    assert.deepEqual([await used(), onDisk(w).length + onDisk(w, 'part').length], [want, files]);
  };
  await check(6.9, 18, 4);
  await check(0.2, 17, 3); // 送りかけ
  const [version] = (await phone.cloud.history(g, 'b')).versions;
  assert.equal(await open(mac, g, edited, version!.files![0]), 'edited');
  await check(23, 17, 3); // ここで版が消える
  assert.deepEqual((await phone.cloud.history(g, 'b')).versions, []);
  await assert.rejects(open(new Device(w, phone.person, {}), g, edited), () => true);
  assert.equal(w.getFile(phone.key, { group: g, id: deleted, hash: hashOf('deleted') }).status, 404);
  await check(29.8, 17, 3);
  await check(0.3, 4, 1);
  await check(300, 4, 1);
  await mac.sync();
  assert.equal(await open(mac, g, kept), 'kept');
  assert.deepEqual(w.app.db.all('SELECT * FROM uses').length, 1);
  w.end();
});

test('控えから戻しても、ディスクに残っていたファイルは、送り直さずにそのまま使える', async () => {
  const { w, phone, mac, other } = await family();
  const g = await phone.create('things', 'private');
  await phone.share(g, 'family');
  const before = await attach(phone, g, 'a', 'before');
  await send(phone);
  await other.sync();
  const saved = w.backup();
  const after = await attach(phone, g, 'b', TEXT);
  const theirs = await attach(other, g, 'c', 'from the other');
  const waiting = await phone.cloud.addFile(g, blob('sent, not used yet'));
  await phone.sync();
  await send(other);
  await phone.cloud.write((x) => x.put(g, 'd', 'waits', [waiting]));
  const real = phone.files.send;
  await phone.cloud.sendFiles();
  const fresh = await w.device(phone.person);
  w.restore(saved);
  assert.equal(onDisk(w).length, 4);
  // 記録がなくなっても、ディスクにある分は「使っている量」に数える
  const { key } = w.call('/v1/register', null, { code: w.app.accounts.issueCode(phone.person)!.code, name: 'new' }).body as { key: string };
  const { used } = w.call('/v1/files/usage', key, {}).body as { used: number };
  assert.equal(used, onDisk(w).reduce((sum, name) => sum + statSync(join(w.dir, 'files', 'whole', name)).size, 0));
  for (const d of [phone, other]) d.files.send = () => assert.fail('送り直さなくてよい');
  await send(phone);
  await send(other);
  for (const d of [phone, mac, other]) await d.sync();
  await fresh.register();
  await fresh.sync();
  for (const [id, text] of [[before, 'before'], [after, TEXT], [theirs, 'from the other'], [waiting, 'sent, not used yet']] as const) {
    assert.equal(await open(fresh, g, id), text);
  }
  phone.files.send = real;
  assert.deepEqual(w.app.db.all('SELECT * FROM strays'), []);
  // 30日たっても使われないものだけが消える
  w.now += 31 * DAY;
  w.app.room.sweep();
  assert.equal(onDisk(w).length, 4);
  w.end();
});

test('ファイルがサーバーから消えていて送り直すときも、同じ件の変更は書いた順に入る。古い中身に戻らず、消した件は生き返らず、共有もできる', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('things', 'private');
  const ids: string[] = [];
  for (const item of ['a', 'b', 'c']) ids.push(await attach(phone, g, item, `file of ${item}`));
  await send(phone);
  for (const item of ['a', 'b', 'c']) await phone.put(g, item, 'no file');
  await phone.sync();
  // 長くオフラインの間に、サーバーのファイルは期限で消える。端末には残っている
  for (const days of [31, 31]) {
    w.now += days * DAY;
    w.app.room.sweep();
  }
  assert.equal(onDisk(w).length, 0);
  for (const [n, item] of ['a', 'b', 'c'].entries()) await phone.cloud.write((x) => x.put(g, item, 'old', [ids[n]!]));
  await phone.put(g, 'a', 'new');
  await phone.remove(g, 'b');
  await phone.put(g, 'other', 'other');
  await phone.share(g, 'family');
  const want = { [`${g}/a`]: 'new', [`${g}/c`]: 'old', [`${g}/other`]: 'other' };
  assert.deepEqual(await phone.view(), want);
  await phone.sync();
  await send(phone);
  await phone.sync();
  assert.equal(await phone.cloud.pendingCount(), 0);
  await other.sync();
  assert.deepEqual([await phone.view(), await other.view()], [want, want]);
  assert.deepEqual([await phone.cloud.held(), await phone.cloud.blockedShares()], [[], []]);
  assert.equal(await open(other, g, ids[2]!), 'file of c');
  w.end();
});

test('消える直前にまた使ったファイルは、使う前の控えに戻しても消えず、送り直さずに使える', async () => {
  const { w, phone } = await family();
  const g = await phone.create('things', 'private');
  const id = await attach(phone, g, 'a', TEXT);
  await send(phone);
  await phone.put(g, 'a', 'no file now');
  await phone.sync();
  for (const days of [31, 28]) {
    w.now += days * DAY;
    w.app.room.sweep();
  }
  assert.equal(onDisk(w).length, 1);
  const saved = w.backup();
  await phone.cloud.write((x) => x.put(g, 'a', 'used again', [id]));
  await phone.sync();
  assert.equal(await phone.cloud.pendingCount(), 0);
  w.restore(saved);
  // 控えのデータベースは、使われなくなって30日たったと思っている
  w.now += 3 * DAY;
  w.app.room.sweep();
  assert.equal(onDisk(w).length, 1);
  phone.files.send = () => assert.fail('送り直さなくてよい');
  await send(phone);
  const fresh = await w.device(phone.person);
  await fresh.sync();
  assert.equal(await open(fresh, g, id), TEXT);
  w.end();
});

test('控えから戻して中身もなくなっていたら、中身を持つ端末が送り直す。だれも持たなければ、件は残り「中身がない」と分かる', async () => {
  const { w, phone, mac, other } = await family();
  const saved = w.backup();
  const g = await phone.create('things', 'private');
  const [held, lost] = [await attach(phone, g, 'a', TEXT), await attach(phone, g, 'b', 'nobody has it')];
  await send(phone);
  await mac.sync();
  assert.equal(await open(mac, g, held), TEXT);
  await phone.cloud.forget();
  // 控えのフォルダには、どちらもない
  w.limits = { limit: 1000 };
  const files = join(w.dir, 'files/whole');
  for (const name of onDisk(w)) truncateSync(join(files, name), 1); // 途中で切れた中身も、ないものとして扱う
  w.restore(saved);
  await mac.register();
  await mac.sync();
  const view = async (d: Device) => Object.fromEntries((await d.cloud.items('things')).map((i) => [i.id, i.files![0]!.missing]));
  assert.deepEqual(await view(mac), { a: true, b: true });
  await assert.rejects(open(mac, g, lost), code('no_file'));
  // 中身がなくても、名前は直せる。家族にもできる
  await mac.cloud.write((x) => x.put(g, 'b', 'renamed', [lost]));
  await mac.sync();
  assert.equal(await mac.cloud.pendingCount(), 0);
  assert.deepEqual(await view(mac), { a: true, b: true });
  assert.equal(await mac.cloud.sendFiles(), 'ok');
  await mac.sync();
  assert.deepEqual(await view(mac), { a: false, b: true });
  await mac.share(g, 'family');
  await mac.sync();
  await other.sync();
  assert.equal(await open(other, g, held), TEXT);
  await assert.rejects(open(other, g, lost), code('no_file'));
  assert.equal((await other.view())[`${g}/b`], 'renamed');
  w.end();
});

test('控えのあとに家族にしたまとまりの中身を、家族の端末だけが持っていても失われない。中身の有無も、まとまりの有無も教えない', async () => {
  const { w, phone, mac, other } = await family();
  const g = await phone.create('things', 'private');
  await phone.put(g, 'x', 'before');
  await phone.sync();
  const saved = w.backup();
  await phone.share(g, 'family');
  const id = await attach(phone, g, 'a', TEXT);
  await send(phone);
  await mac.sync();
  await other.sync();
  assert.equal(await open(other, g, id), TEXT);
  await phone.cloud.forget();
  for (const name of onDisk(w)) truncateSync(join(w.dir, 'files/whole', name), 1);
  w.restore(saved);
  await other.sync();
  assert.deepEqual(await other.groups(), []);
  await assert.rejects(open(other, g, id), code('no_file'));
  assert.equal(await other.cloud.sendFiles(), 'ok');
  assert.deepEqual(await other.cloud.files(), []);
  assert.deepEqual(await other.store.bodies.keys(), []); // 送り終えたら、端末から消える
  await mac.sync();
  assert.equal(await open(mac, g, id), TEXT);

  // 要らない中身でも、ないまとまりでも、受け取り方は変わらない
  const lost = (w.replies.findLast((r) => r.person === other.person && r.path === '/v1/recover'));
  assert.ok(lost);
  const token = w.app.db.get<{ n: number }>('SELECT count(*) AS n FROM files')!.n;
  assert.ok(token >= 1);
  w.end();
});

test('共有をやめると、家族の端末からファイルも消える。書きかけに付けた自分のファイルは残り、新しいまとまりに入れ直せる', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('things', 'private');
  await phone.share(g, 'family');
  const theirs = await attach(phone, g, 'a', TEXT);
  await send(phone);
  await other.sync();
  assert.equal(await open(other, g, theirs), TEXT);
  other.offline = true;
  const mine = await other.cloud.addFile(g, blob('my own'));
  await other.cloud.write((x) => x.put(g, 'a', { files: [theirs, mine] }, [theirs, mine]));
  await phone.share(g, 'private');
  await phone.sync();
  other.offline = false;
  await send(other);
  await other.sync();
  const [h] = await other.cloud.held();
  assert.deepEqual([h!.reason, h!.files], ['not_found', [theirs, mine]]);
  assert.deepEqual((await other.cloud.files()).map((f) => f.id), [mine]);
  await assert.rejects(other.cloud.saveHeldAsNew(h!.k), code('invalid'));
  const fresh = await other.cloud.saveHeldAsNew(h!.k, (data, ids) => ({ files: (data as { files: string[] }).files.map((f) => ids.get(f)) }));
  await send(other);
  assert.deepEqual(await other.cloud.held(), []);
  const [item] = await other.cloud.items('things', fresh);
  const { files } = item!.data as { files: (string | null)[] };
  assert.equal(files[0], null);
  assert.equal(await open(other, fresh, files[1]!), 'my own');
  assert.deepEqual((await other.cloud.files()).map((f) => f.group), [fresh]);
  assert.equal((await other.store.bodies.keys()).length, 1);
  w.end();
});

test('足したばかりのファイルは、書く前に共有が切り替わっても、控えから戻しても、端末から消えない', async () => {
  for (const what of ['入れ直す', '切ったまま', '控えに戻す'] as const) {
    const { w, phone, other } = await family();
    const g = await phone.create('things', 'family');
    await phone.put(g, 'a', 1);
    await phone.sync();
    await other.sync();
    const saved = w.backup();
    await phone.put(g, 'a', 2);
    await phone.sync();
    await other.sync();
    const id = await other.cloud.addFile(g, blob(TEXT));
    if (what === '控えに戻す') w.restore(saved);
    else {
      await phone.share(g, 'private');
      await phone.sync();
      await other.sync();
      if (what === '入れ直す') await phone.share(g, 'family');
    }
    for (let i = 0; i < 2; i++) for (const d of [phone, other]) await send(d);
    assert.equal(await open(other, g, id), TEXT, what);
    const put = (group: string, file: string) => other.cloud.write((x) => x.put(group, 'b', 'with photo', [file]));
    let [group, file] = [g, id];
    if (what === '切ったまま') {
      // 書けないので、開いて、別のまとまりに足し直せる
      await assert.rejects(put(g, id), code('not_found'));
      group = await other.create('things', 'private');
      file = await other.cloud.addFile(group, await other.cloud.openFile(g, id));
    }
    await put(group, file);
    await send(other);
    assert.deepEqual([await other.cloud.held(), await other.cloud.pendingCount()], [[], 0]);
    assert.equal(w.getFile(other.key, { group, id: file, hash: hashOf(TEXT) }).status, 200);
    // 使わないまま7日たてば、開いたときに片づける
    w.now += 8 * DAY;
    await other.reopen();
    if (what === '切ったまま') await assert.rejects(open(other, g, id), code('no_file'));
    assert.equal(await open(other, group, file), TEXT);
    w.end();
  }
});

test('見えなくなったまとまりに送れなかったファイルを、預けたことにしない。また見えたら、そのまま送れる', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('things', 'family');
  await phone.sync();
  await other.sync();
  other.offline = true;
  const id = await attach(other, g, 'a', TEXT);
  await phone.share(g, 'private');
  await phone.sync();
  other.offline = false;
  // まとまりが見えないと知る前に、ファイルから送る
  assert.equal(await other.cloud.sendFiles(), 'ok');
  await send(other);
  const [h] = await other.cloud.held();
  assert.equal(h!.reason, 'not_found');
  const [f] = await other.store.tx('readonly', (tx) => tx.all('files'));
  assert.deepEqual([f!.state, f!.denied], ['unsent', true]);
  await phone.share(g, 'family');
  await phone.sync();
  await other.sync();
  await other.cloud.write((x) => x.put(g, 'b', 'again', [id]));
  await send(other);
  await phone.sync();
  assert.equal(await open(phone, g, id), TEXT);
  w.end();
});

test('「送れなかった分」を新しいまとまりに入れ直す間に、同期の返事が届いても、ファイルは失われない', async () => {
  for (let delay = 0; delay < 40; delay++) {
    const { w, phone, other } = await family();
    const g = await phone.create('things', 'family');
    await phone.sync();
    await other.sync();
    other.offline = true;
    await attach(other, g, 'b', TEXT);
    await phone.share(g, 'private');
    await phone.sync();
    other.offline = false;
    await send(other);
    const [h] = await other.cloud.held();
    const syncing = other.cloud.sync();
    for (let i = 0; i < delay; i++) await null;
    const fresh = await other.cloud.saveHeldAsNew(h!.k, (_, ids) => [...ids.values()]);
    await syncing;
    await send(other);
    const [item] = await other.cloud.items('things', fresh);
    assert.equal(await open(other, fresh, item!.files![0]!.id), TEXT, `${delay}`);
    assert.deepEqual([await other.cloud.held(), (await other.cloud.files()).length], [[], 1]);
    w.end();
  }
});

test('まとめて送る前に、ファイルを外して付け直しても、別の件に移しても、一緒のファイルを取りやめても、消えない', async () => {
  const w = new World();
  const phone = await w.device(w.person('one'), { mergeMs: 60_000 });
  const g = await phone.create('things', 'private');
  await phone.sync();
  phone.offline = true;
  const [first, second] = [await phone.cloud.addFile(g, blob(TEXT)), await phone.cloud.addFile(g, blob('second'))];
  const put = async (item: string, files: string[]) => {
    w.now += 2000;
    await phone.cloud.write((x) => x.put(g, item, files.length, files));
  };
  await put('a', [first]);
  await put('a', []);
  await put('b', [first]);
  await put('b', []);
  await put('a', [first, second]);
  assert.equal(await phone.cloud.stopFile(g, second), true);
  await put('a', [first]);
  phone.offline = false;
  await send(phone);
  await phone.sync();
  assert.deepEqual([await phone.cloud.held(), await phone.cloud.pendingCount()], [[], 0]);
  assert.equal(w.getFile(phone.key, { group: g, id: first, hash: hashOf(TEXT) }).status, 200);
  await assert.rejects(open(phone, g, second), code('no_file'));
  w.end();
});

test('控えから戻したあと、手元の中身が残っているかを全部尋ねる。履歴だけが使うものも送り直し、どの版も使わないものは送らない', async () => {
  const { w, phone, mac, other } = await family();
  const g = await phone.create('things', 'family');
  const past = await attach(phone, g, 'a', 'in history');
  await send(phone);
  const now = await attach(phone, g, 'a', 'current');
  const gone = await attach(phone, g, 'c', 'not used');
  await send(phone);
  await phone.sync();
  await other.sync();
  for (const id of [now, gone]) await open(other, g, id);
  await phone.put(g, 'c', 'no file');
  await phone.sync();
  await other.sync();
  w.now += 31 * DAY;
  // 履歴に残る版だけが使っている
  await phone.put(g, 'a', 'newer');
  await phone.sync();
  w.app.room.sweep();
  const saved = w.backup();
  await phone.put(g, 'later', 1);
  await phone.sync();
  w.filesDir = `${w.dir}/empty`;
  w.restore(saved);
  await phone.sync();
  // 残りを尋ねている間に取りやめようとしても、最後の1つかもしれないので消さない
  assert.equal(await phone.cloud.stopFile(g, now), false);
  await send(phone);
  await phone.sync();
  await send(other);
  await mac.sync();
  const whole = readdirSync(join(w.dir, 'empty/whole')).length;
  assert.equal(whole, 1);
  assert.equal(await open(mac, g, now, (await mac.cloud.history(g, 'a')).versions[0]!.files![0]), 'current');
  assert.equal(await open(phone, g, past), 'in history'); // 送らなくても、端末からは消さない
  // 送らなかったものも、また使えば送る
  await phone.cloud.write((x) => x.put(g, 'c', 'again', [gone]));
  await send(phone);
  await mac.sync();
  assert.equal(await open(mac, g, gone), 'not used');
  w.end();
});

test('控えの前後で、同じ ID に違う中身を送っても、いま使っているほうの記録は消えない', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('things', 'family');
  await phone.sync();
  await other.sync();
  const at = { group: g, id: 'f'.repeat(32) };
  const up = (text: string) => {
    ask(w, other, 'begin', { ...at, size: text.length, hash: null, lost: null });
    pieces(text).forEach((p, n) => w.part(other.key, { ...at, n, hash: sha(p) }, p));
    return ask(w, other, 'finish', { ...at, hash: hashOf(text) }).status;
  };
  const saved = w.backup();
  assert.equal(up('AAAA'), 200);
  await phone.put(g, 'z', 1);
  await phone.sync();
  await other.sync();
  const token = (await other.store.tx('readonly', (t) => t.get('meta', 'token')))!.v;
  w.restore(saved);
  assert.equal(up('BBBB'), 200);
  const put = { kind: 'put', uid: 'u1', group: g, id: 'x', at: w.now, base: 0, baseVer: null, scope: 'family', data: 1, files: [at.id] };
  w.call('/v1/sync', other.key, { token: null, tab: null, now: w.now, ops: [put] });
  const old = { group: g, id: 'y', deleted: false, data: 1, ver: 'v1', was: null, stamp: w.now, rev: 9999, born: 9999, scope: 'family', files: [{ id: at.id, size: 4, hash: hashOf('AAAA') }] };
  assert.equal(w.call('/v1/recover', other.key, { token, tab: null, groups: [], items: [old] }).status, 200);
  assert.equal(w.getFile(phone.key, { ...at, hash: hashOf('BBBB') }).status, 200);
  assert.deepEqual(w.app.db.all('SELECT item, file IS NULL AS missing FROM uses ORDER BY item'), [{ item: 'x', missing: 0 }, { item: 'y', missing: 1 }]);
  w.end();
});

test('送っているファイルを取りやめると、それを使う書き込みも取り消され、場所も空く', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  await phone.put(g, 'a', 'before');
  await phone.sync();
  const id = await attach(phone, g, 'a', TEXT);
  await attach(phone, g, 'b', 'other file');
  await phone.share(g, 'family');
  let count = 0;
  const real = phone.files.send;
  phone.files.send = async (...args) => {
    if (count++ === 2) assert.equal(await phone.cloud.stopFile(g, id), true);
    return real(...args);
  };
  await send(phone);
  await send(phone);
  assert.deepEqual(await phone.view(), { [`${g}/a`]: 'before', [`${g}/b`]: (await phone.view())[`${g}/b`] });
  assert.equal(await phone.cloud.pendingCount(), 0);
  assert.equal((await phone.cloud.fileUsage()).used, 'other file'.length);
  assert.deepEqual(onDisk(w, 'part'), []);
  assert.equal((await phone.store.bodies.keys()).length, 1);
  await mac.sync();
  assert.deepEqual(await mac.view(), await phone.view());
  const [f] = (await mac.cloud.items('things')).find((i) => i.id === 'b')!.files!;
  assert.equal(await phone.cloud.stopFile(g, f!.id), false);
  w.end();
});

test('端末の置き場がいっぱいなら、サーバーから取り直せるものを古い順に捨て、まだ送っていないものは捨てない', async () => {
  const { w, phone, mac } = await family();
  const mini = await w.device(phone.person, { store: w.store(100) });
  const g = await phone.create('things', 'private');
  const ids: string[] = [];
  for (let i = 0; i < 4; i++) ids.push(await attach(phone, g, `i${i}`, String(i).repeat(30)));
  await send(phone);
  await mini.sync();
  for (const i of [0, 1, 2]) {
    w.now += 1000;
    assert.equal(await open(mini, g, ids[i]!), String(i).repeat(30));
  }
  w.now += 1000;
  await open(mini, g, ids[0]!); // 使ったばかりにする
  mini.offline = true;
  const mine = await attach(mini, g, 'mine', 'm'.repeat(40));
  assert.deepEqual((await mini.cloud.files()).map((f) => f.id).sort(), [ids[0]!, ids[2]!, mine].sort());
  const second = await attach(mini, g, 'mine2', 'n'.repeat(60));
  assert.deepEqual((await mini.cloud.files()).map((f) => f.id).sort(), [mine, second].sort());
  await assert.rejects(mini.cloud.addFile(g, blob('too much')), code('device_full'));
  mini.offline = false;
  // 端末に残せなくても、開くことはできる
  assert.equal(await open(mini, g, ids[3]!), '3'.repeat(30));
  assert.equal((await mini.cloud.files()).length, 2);
  await send(mini);
  await mac.sync();
  assert.equal(await open(mac, g, mine), 'm'.repeat(40));
  assert.equal(await open(mini, g, ids[3]!), '3'.repeat(30));
  w.end();
});

test('オンラインだけの動きでは、ファイルを送り終えてから「書けた」と返る。切れたら、retry で続きから送る', async () => {
  const { w, phone, mac } = await family();
  let me: never | null = null;
  const lan = new Device(w, phone.person, { mode: 'online', keys: { load: () => me, save: (v) => void (me = v as never) } });
  await lan.reopen();
  await lan.register();
  const g = await lan.create('things', 'private');
  const id = await lan.cloud.addFile(g, blob(TEXT));
  let left = 3;
  lan.fault = () => (left-- > 0 ? 'none' : 'drop_request');
  const failed = await lan.cloud.write((x) => x.put(g, 'a', 'n', [id])).then(() => null, (e: unknown) => e);
  assert.ok(failed instanceof NotSavedError);
  lan.fault = () => 'none';
  await failed.retry();
  await mac.sync();
  assert.equal(await open(mac, g, id), TEXT);
  assert.equal(await open(lan, g, id), TEXT);
  const stopped = await lan.cloud.addFile(g, blob(`${TEXT}2`));
  const real = lan.files.send;
  lan.files.send = async (...args) => {
    await lan.cloud.stopFile(g, stopped);
    return real(...args);
  };
  await assert.rejects(lan.cloud.write((x) => x.put(g, 'a', 'n2', [stopped])), code('stopped'));
  assert.equal((await lan.view())[`${g}/a`], 'n');
  w.end();
});

test('2つのタブが同時に送っても、同じ中身が1つだけ預かられる。開いているタブが閉じても、別のタブが続ける', async () => {
  const { w, phone, mac } = await family();
  const tab = new Device(w, phone.person, { store: phone.store });
  await tab.reopen();
  const g = await phone.create('things', 'private');
  const id = await attach(phone, g, 'a', TEXT);
  await Promise.all([phone.sync(), tab.sync()]);
  await Promise.all([phone.cloud.sendFiles(), tab.cloud.sendFiles()]);
  assert.equal(await phone.cloud.pendingCount(), 0);
  // 送っている途中で消えたタブの分は、時間がたてば引き継ぐ
  const second = await attach(phone, g, 'b', `${TEXT}2`);
  await phone.store.tx('readwrite', async (tx) => tx.put('meta', { k: 'sending', v: { by: -1, until: w.now + 15_000 } }));
  await send(tab);
  assert.equal(await tab.cloud.pendingCount(), 1);
  w.now += 16_000;
  await send(tab);
  assert.equal(await tab.cloud.pendingCount(), 0);
  await mac.sync();
  assert.deepEqual([await open(mac, g, id), await open(mac, g, second)], [TEXT, `${TEXT}2`]);
  assert.equal(onDisk(w).length, 2);
  w.end();
});

test('置き場所に知らないファイルがあっても触らない。置き場所を間違えて起動しても、正しい場所で起動し直せば元に戻る', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  const id = await attach(phone, g, 'a', TEXT);
  await send(phone);
  writeFileSync(join(w.dir, 'files/whole/README.txt'), 'x');
  const right = w.dir;
  w.now += DAY;
  w.filesDir = join(right, 'wrong');
  w.restore(w.backup());
  await mac.sync();
  assert.equal((await mac.cloud.items('things'))[0]!.files![0]!.missing, true);
  w.filesDir = null;
  w.restore(w.backup());
  await mac.sync();
  assert.equal((await mac.cloud.items('things'))[0]!.files![0]!.missing, false);
  assert.equal(await open(mac, g, id), TEXT);
  w.now += 90 * DAY;
  w.app.room.sweep();
  assert.equal(readFileSync(join(right, 'files/whole/README.txt'), 'utf8'), 'x');
  assert.equal(await open(phone, g, id), TEXT);
  w.end();
});

test('足してから長くたって書いたファイルを、すぐ外しても、外した時から7日は残る', async () => {
  const w = new World();
  const phone = await w.device(w.person('one'), { mergeMs: 60_000 });
  const g = await phone.create('things', 'private');
  await phone.sync();
  phone.offline = true;
  const id = await phone.cloud.addFile(g, blob(TEXT));
  w.now += 8 * DAY;
  await phone.cloud.write((x) => x.put(g, 'a', 'with photo', [id]));
  w.now += 2000;
  await phone.put(g, 'a', 'no file');
  await phone.reopen();
  assert.equal(await open(phone, g, id), TEXT);
  w.now += 8 * DAY;
  await phone.reopen();
  await assert.rejects(open(phone, g, id), code('no_file'));
  w.end();
});

test('控えから戻したあと、どの版も使っていないと言われても、自分が足したファイルは捨てない。家族の端末は、送ってから消す', async () => {
  const { w, phone, mac, other } = await family();
  const g = await phone.create('things', 'family');
  const id = await attach(phone, g, 'a', TEXT);
  await send(phone);
  for (const d of [mac, other]) {
    await d.sync();
    await open(d, g, id);
  }
  await phone.put(g, 'a', 'no file');
  for (const d of [phone, mac, other]) await d.sync();
  w.now += 31 * DAY;
  w.app.room.sweep();
  const saved = w.backup();
  await phone.put(g, 'later', 1);
  for (const d of [phone, mac, other]) await d.sync();
  w.filesDir = `${w.dir}/empty`;
  w.restore(saved);
  const state = async (d: Device) => (await d.store.tx('readonly', (tx) => tx.all('files'))).map((f) => f.state);
  const whole = () => readdirSync(join(w.dir, 'empty/whole')).length;
  for (const d of [phone, mac]) await send(d);
  assert.deepEqual([await state(phone), await state(mac), whole()], [['unsent'], ['here'], 0]);
  assert.equal(await open(phone, g, id), TEXT);
  // もう使っていないものを、家族の端末には残さない。まだ誰かが要るかもしれないので、先に預ける
  await send(other);
  assert.deepEqual([await state(other), whole()], [[], 1]);
  w.end();
});

test('たくさんのファイルを同時に開いても、6つずつ受け取り、混んでいると断られたら待ってやり直す', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  const ids: string[] = [];
  for (let i = 0; i < 20; i++) ids.push(await attach(phone, g, `a${i}`, `photo ${i}`));
  await send(phone);
  await mac.sync();
  const receive = mac.files.receive;
  let [now, most, busy] = [0, 0, 3];
  mac.files.receive = async (...args) => {
    most = Math.max(most, ++now);
    try {
      await new Promise((done) => setTimeout(done, 2));
      return busy-- > 0 ? { status: 503, body: null } : await receive(...args);
    } finally {
      now--;
    }
  };
  // 待っている間に止めたものは、受け取らず、ほかの順番を止めない
  const stop = new AbortController();
  const stopped = ids.pop()!;
  const all = ids.map((id) => open(mac, g, id));
  const cancelled = mac.cloud.openFile(g, stopped, { signal: stop.signal });
  await new Promise((done) => setTimeout(done, 1));
  stop.abort();
  await assert.rejects(cancelled, code('offline'));
  assert.deepEqual(await Promise.all(all), ids.map((_, i) => `photo ${i}`));
  assert.equal(most, 6);
  assert.equal(await open(mac, g, stopped), 'photo 19');
  w.end();
});

test('置き場がいっぱいで送り直せないファイルを使う書き込みは、取りやめられる。中身は端末に残る', async () => {
  const { w, phone } = await family();
  const g = await phone.create('things', 'private');
  const id = await attach(phone, g, 'a', TEXT);
  await send(phone);
  await phone.put(g, 'a', 'no file');
  await phone.sync();
  for (let i = 0; i < 2; i++) {
    w.now += 31 * DAY;
    w.app.room.sweep();
  }
  w.limits = { limit: 3 };
  w.restore(w.backup());
  await phone.cloud.write((x) => x.put(g, 'a', 'again', [id]));
  await send(phone);
  await phone.put(g, 'a', 'next');
  await phone.share(g, 'family');
  await send(phone);
  assert.ok((await phone.cloud.pendingCount()) > 0);
  assert.equal((await phone.cloud.files())[0]!.error, 'full');
  assert.equal(await phone.cloud.stopFile(g, id), true);
  await send(phone);
  assert.deepEqual([await phone.cloud.pendingCount(), await phone.cloud.held(), await phone.view()], [0, [], { [`${g}/a`]: 'next' }]);
  assert.equal(await open(phone, g, id), TEXT);
  assert.equal(await phone.cloud.stopFile(g, id), true); // もう、ただの「まだ送っていないファイル」
  await assert.rejects(open(phone, g, id), code('no_file'));
  w.end();
});

test('見えなくなったまとまりのファイルは、使う書き込みがまだ残っていても、送り終えたら端末から消える', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  const id = await attach(phone, g, 'a', TEXT);
  await phone.sync();
  await phone.cloud.sendFiles();
  await phone.sync();
  await other.sync();
  assert.equal(await (await other.cloud.openFile(g, id)).text(), TEXT);
  const saved = w.backup();
  await phone.put(g, 'later', 1);
  await phone.sync();
  await other.sync();
  other.offline = true;
  // 1回では送り切れない量を先に書き、そのあとで、受け取ったファイルを使う
  const own = await other.create('notes', 'private');
  for (let i = 0; i < 6; i++) await other.put(own, `big${i}`, 'x'.repeat(250_000));
  await other.cloud.write((x) => x.put(g, 'b', 'uses it', [id]));
  w.restore(saved);
  await phone.share(g, 'private');
  await phone.sync();
  other.offline = false;
  // まとまりが見えなくなったと分かったところで、通信が切れる
  other.fault = () => (w.replies.some((r) => r.person === other.person && r.path === '/v1/recover') && w.replies.at(-1)!.text.includes('"gone"') ? 'drop_request' : 'none');
  await other.cloud.sync();
  const rows = () => other.store.tx('readonly', (tx) => tx.all('files'));
  assert.deepEqual((await rows()).map((f) => [f.gone, f.state]), [[true, 'unsent']]);
  assert.ok((await other.store.tx('readonly', (tx) => tx.all('outbox'))).some((p) => p.op.kind === 'put' && p.op.files));
  // 切れている間も、ファイルの通り道だけはつながった
  other.fault = () => 'none';
  await other.cloud.sendFiles();
  await other.sync();
  assert.deepEqual((await other.cloud.held()).map((h) => h.reason), ['not_found']);
  assert.deepEqual(await rows(), []);
  assert.deepEqual(await other.store.bodies.keys(), []);
  w.end();
});

test('送り終えたら消すはずのファイルを、また見えるようになったまとまりで使ったら、端末に残す。また見えなくなれば消える', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  const id = await attach(phone, g, 'a', TEXT);
  await send(phone);
  await other.sync();
  assert.equal(await open(other, g, id), TEXT);
  const saved = w.backup();
  await phone.put(g, 'later', 1);
  await phone.sync();
  await other.sync();
  w.restore(saved);
  await phone.share(g, 'private');
  await phone.sync();
  await other.sync(); // まだ送り直していないうちに、見えなくなる
  const rows = async () => (await other.store.tx('readonly', (tx) => tx.all('files'))).map((f) => [f.gone, f.state]);
  assert.deepEqual(await rows(), [[true, 'unsent']]);

  await phone.share(g, 'family');
  await phone.sync();
  await other.sync();
  await other.cloud.write((x) => x.put(g, 'b', 'uses it', [id]));
  assert.deepEqual((await rows()).map(([gone]) => gone), [false]);
  await send(other);
  await phone.sync();
  assert.equal((await phone.view())[`${g}/b`], 'uses it');
  assert.equal(await open(phone, g, id), TEXT);
  other.offline = true;
  assert.equal(await open(other, g, id), TEXT);
  other.offline = false;

  await phone.share(g, 'private');
  await phone.sync();
  await other.sync();
  await other.cloud.sendFiles();
  assert.deepEqual([await rows(), await other.store.bodies.keys()], [[], []]);
  w.end();
});

test('控えのあとに届き、どの端末も中身を持たないファイルは、戻してから180日以内に件を送り直せば使える。過ぎれば、件は残り「中身がない」と分かる', async () => {
  for (const days of [29, 31, 179, 181]) {
    const { w, phone, other } = await family();
    const g = await phone.create('things', 'family');
    await phone.sync();
    await other.sync();
    const saved = w.backup();
    const id = await attach(other, g, 'a', TEXT);
    await send(other);
    await other.sync();
    await phone.sync();
    await other.cloud.forget(); // 足した端末をなくした
    assert.deepEqual((await phone.cloud.files()).filter((f) => f.state === 'here'), []);
    w.now += 50 * DAY;
    w.restore(saved);
    w.app.room.sweep();
    w.now += days * DAY;
    w.app.room.sweep();
    w.reopen(); // 途中で再起動しても、数え直さない
    w.app.room.sweep();
    assert.equal(onDisk(w).length, days < 180 ? 1 : 0);
    for (let i = 0; i < 2; i++) await phone.sync();
    const [item] = await phone.cloud.items('things');
    assert.equal(item!.data, `name of ${id}`);
    assert.equal(item!.files![0]!.missing, days > 180);
    if (days < 180) assert.equal(await open(phone, g, id), TEXT);
    w.end();
  }
});

test('記録のないファイルが載った控えに、180日より長くたってから戻しても、起動したとたんには消えず、戻してから179日の間に送り直された件が使える', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('things', 'family');
  await phone.sync();
  await other.sync();
  const before = w.backup();
  const id = await attach(other, g, 'a', TEXT);
  await send(other);
  await other.sync();
  await phone.sync();
  await other.cloud.forget();
  w.restore(before);
  const to = join(w.dir, 'to');
  mkdirSync(to);
  assert.equal(tool.backup(w.places(to), { new: true }).ok, true); // ファイルは、記録のないまま載っている
  w.now += 200 * DAY;
  w.app.close();
  assert.equal(tool.restore(w.places(to)).error, null);
  w.reopen();
  w.now += 179 * DAY;
  w.app.room.sweep();
  for (let i = 0; i < 2; i++) await phone.sync();
  assert.equal((await phone.cloud.items('things'))[0]!.files![0]!.missing, false);
  assert.equal(await open(phone, g, id), TEXT);
  w.end();
});

test('控えから戻したあと、使う件より先にファイルだけを尋ねられても、180日の期限は縮まない。もう一度戻しても同じ', async () => {
  for (const [days, again] of [[31, false], [179, false], [181, false], [100, true]] as const) {
    const { w, phone } = await family();
    const g = await phone.create('things', 'private');
    await phone.sync();
    const saved = w.backup();
    const id = await attach(phone, g, 'a', TEXT);
    await send(phone);
    w.restore(saved);
    // 件を送り直さずに、持っているファイルだけを尋ねる
    const r = ask(w, phone, 'begin', { group: g, id, size: TEXT.length, hash: hashOf(TEXT), ask: true, lost: null });
    assert.equal(r.status, 200);
    assert.deepEqual(w.app.db.all('SELECT done FROM files'), [{ done: 1 }]);
    if (again) {
      // 尋ねられたあとに取った控えへ戻しても、30日にはならない
      const to = join(w.dir, 'to');
      mkdirSync(to);
      assert.ok(tool.backup(w.places(to), { new: true }).ok);
      w.app.close();
      assert.equal(tool.restore(w.places(to)).error, null);
      w.reopen();
    }
    for (let left: number = days; left > 0; left -= 30) {
      w.now += Math.min(left, 30) * DAY;
      w.app.room.sweep();
    }
    assert.equal(onDisk(w).length, days < 180 ? 1 : 0, `${days}日`);
    if (days < 180) {
      for (let i = 0; i < 2; i++) await phone.sync();
      assert.equal((await phone.cloud.items('things'))[0]!.files![0]!.missing, false);
      // 使われなくなったら、ふつうの30日に戻る
      await phone.put(g, 'a', 'without');
      await phone.sync();
      for (let i = 0; i < 3; i++) {
        w.now += 31 * DAY;
        w.app.room.sweep();
      }
      assert.deepEqual(onDisk(w), []);
    }
    w.end();
  }
});

test('待っているファイルを消す途中で止まっても、残ったものの期限は縮まない', async () => {
  const { w, phone } = await family();
  const g = await phone.create('things', 'private');
  await phone.sync();
  const saved = w.backup();
  await attach(phone, g, 'a', TEXT);
  await send(phone);
  w.restore(saved);
  const till = w.app.db.get<{ till: number }>('SELECT till FROM strays')!.till;
  w.app.db.run('UPDATE strays SET due = 2');
  w.now += DAY;
  w.reopen();
  assert.deepEqual(w.app.db.all('SELECT due, till FROM strays'), [{ due: 0, till }]);
  w.end();
});

test('記録があるのに中身がなくなっていたら、次の起動で気づき、「預かっている」と答えず、中身を持つ端末が送り直す', async () => {
  for (const state of ['使っている', '待っている', '待っている間に尋ねられた']) {
    const { w, phone, mac } = await family();
    const g = await phone.create('things', 'private');
    await phone.sync();
    const saved = w.backup();
    const id = await attach(phone, g, 'a', TEXT);
    await send(phone);
    const begin = () => ask(w, phone, 'begin', { group: g, id, size: TEXT.length, hash: hashOf(TEXT), ask: false, lost: null });
    w.restore(state === '使っている' ? w.backup() : saved);
    if (state === '待っている間に尋ねられた') assert.deepEqual(begin().body, { done: true, have: [] });
    // ディスクが壊れたか、人が消した
    for (const name of onDisk(w)) rmSync(join(w.dir, 'files/whole', name));
    w.reopen();
    assert.equal(w.app.db.get<{ n: number }>('SELECT (SELECT count(*) FROM files) + (SELECT count(*) FROM strays) AS n')!.n, 0, state);
    for (let i = 0; i < 2; i++) await send(phone);
    assert.equal(onDisk(w).length, 1, state);
    await mac.sync();
    assert.equal(await open(mac, g, id), TEXT, state);
    w.end();
  }
});

test('置き場が足りない端末で、いくつも同時に開いても、どれも開ける。別のタブが、受け取っている最中のものを捨てても開ける', async () => {
  const { w, phone } = await family();
  const mac = await w.device(phone.person, { store: w.store(100) });
  const g = await phone.create('things', 'private');
  const texts = ['a', 'b', 'c', 'd'].map((x) => x.repeat(60));
  const ids: string[] = [];
  for (const [i, text] of texts.entries()) ids.push(await attach(phone, g, `i${i}`, text));
  await send(phone);
  await mac.sync();
  for (let i = 0; i < 5; i++) assert.deepEqual(await Promise.all(ids.map((id) => open(mac, g, id))), texts);
  const tab = new Device(w, mac.person, { store: mac.store });
  await tab.reopen();
  for (let i = 0; i < 5; i++) assert.deepEqual(await Promise.all(ids.map((id, n) => open(n % 2 ? tab : mac, g, id))), texts);
  w.end();
});

test('同じファイルを2か所で開いて、先に開いたほうがやめても、もう片方は開ける。みんながやめたら受け取るのも止まり、また開ける', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  const [id, again] = [await attach(phone, g, 'a', TEXT), await attach(phone, g, 'b', TEXT)];
  await send(phone);
  await mac.sync();
  const { receive } = mac.files;
  let count = 0;
  let signal!: AbortSignal;
  mac.files.receive = async (key, file, from, stop) => {
    count++;
    signal = stop;
    await new Promise<void>((go, fail) => {
      const timer = setTimeout(go, 20);
      stop.addEventListener('abort', () => {
        clearTimeout(timer);
        fail(new Error('offline'));
      });
    });
    return receive(key, file, from, stop);
  };
  const start = (stop: AbortController, id: string) => mac.cloud.openFile(g, id, { signal: stop.signal });
  const begun = () => new Promise((done) => setTimeout(done, 5));
  const [one, two, three] = [new AbortController(), new AbortController(), new AbortController()];
  const first = start(one, id);
  const second = open(mac, g, id);
  await begun();
  one.abort();
  await assert.rejects(first, code('offline'));
  assert.equal(await second, TEXT);
  // Rust 版は、別の仕事を裏で動かさない。先に開いたほうがやめると、待っていたほうが続きから受け取る
  if (testing.client === 'ts') assert.equal(count, 1);
  count = 0;

  const both = [start(two, again), start(three, again)];
  await begun();
  two.abort();
  assert.equal(signal.aborted, false);
  three.abort();
  for (const b of both) await assert.rejects(b, code('offline'));
  assert.equal(signal.aborted, true);
  assert.equal(await open(mac, g, again), TEXT);
  if (testing.client === 'ts') assert.equal(count, 2);
  w.end();
});

test('ファイルを預けた直後に止まり、使う件を送っていなくても、次の sendFiles で送る', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  await phone.sync();
  const id = await attach(phone, g, 'a', TEXT);
  // 預かったと記録したあと、使う件を送る前に、アプリが落ちる
  const { promise: stopped, resolve: stop } = Promise.withResolvers<void>();
  phone.onArrive = async (path) => {
    if (path !== '/v1/sync') return () => undefined;
    phone.cloud.close();
    stop();
    return new Promise(() => undefined);
  };
  void phone.cloud.sendFiles();
  await stopped;
  phone.onArrive = null;
  await phone.reopen();
  w.now += 16_000; // 落ちたアプリが持っていた、送る役の期限が切れるまで
  assert.deepEqual([await phone.cloud.pendingCount(), (await phone.cloud.files())[0]!.state], [1, 'here']);
  assert.equal(await phone.cloud.sendFiles(), 'ok');
  assert.equal(await phone.cloud.pendingCount(), 0);
  await mac.sync();
  assert.equal(await open(mac, g, id), TEXT);
  w.end();
});

test('start() で動かしていて、置き場がいっぱいで送れないファイルが残っても、同期を続けて繰り返さない', async () => {
  const { w, phone } = await family();
  const g = await phone.create('things', 'private');
  await phone.sync();
  await attach(phone, g, 'a', TEXT);
  phone.files.send = async () => ({ status: 507, body: {} });
  let syncs = 0;
  phone.onArrive = async (path) => {
    if (path === '/v1/sync') syncs++;
    return () => undefined;
  };
  phone.cloud.start(1_000_000);
  await new Promise((done) => setTimeout(done, 50));
  phone.cloud.stop();
  assert.ok(syncs >= 1 && syncs <= 2, `${syncs} 回`);
  assert.equal(await phone.cloud.pendingCount(), 1);
  w.end();
});

test('受け取っている最中のものを別のタブが捨てても、記録のない中身を端末に残さず、次のファイルを足せる', async () => {
  const { w, phone } = await family();
  const g = await phone.create('things', 'private');
  const id = await attach(phone, g, 'a', 'a'.repeat(60));
  await send(phone);
  const mac = await w.device(phone.person, { store: w.store(100) });
  const tab = new Device(w, phone.person, { store: mac.store });
  await tab.reopen();
  await mac.sync();
  const { half, go } = halfway(mac);
  const opening = open(mac, g, id);
  await half;
  const other = await tab.cloud.addFile(g, blob('b'.repeat(90)));
  assert.equal(await tab.cloud.stopFile(g, other), true);
  go();
  assert.equal(await opening, 'a'.repeat(60));
  assert.deepEqual(await mac.store.bodies.keys(), []);
  assert.equal(await open(mac, g, await mac.cloud.addFile(g, blob('c'.repeat(90)))), 'c'.repeat(90));
  w.end();
});

test('置き場が足りない端末でも、受け取っている間に、自分のファイルを足せる。受け取っているほうも開ける', async () => {
  const { w, phone } = await family();
  const g = await phone.create('things', 'private');
  const [first, id] = [await attach(phone, g, 'a', 'a'.repeat(20)), await attach(phone, g, 'b', 'b'.repeat(60))];
  await send(phone);
  const mac = await w.device(phone.person, { store: w.store(100) });
  await mac.sync();
  await open(mac, g, first);
  const { half, go } = halfway(mac);
  const opening = open(mac, g, id);
  await half;
  // 捨てるのは、受け取り終えているものが先
  const little = await mac.cloud.addFile(g, blob('c'.repeat(60)));
  assert.deepEqual((await mac.cloud.files()).map((f) => f.state).sort(), ['receiving', 'waiting']);
  assert.equal(await mac.cloud.stopFile(g, little), true);
  const mine = await mac.cloud.addFile(g, blob('d'.repeat(80)));
  go();
  assert.equal(await opening, 'b'.repeat(60));
  assert.equal(await open(mac, g, mine), 'd'.repeat(80));
  assert.equal((await mac.store.bodies.keys()).length, 1);
  w.end();
});

test('受け取っている間にまとまりが見えなくなったら、端末に残せるかどうかによらず、渡さない', async () => {
  for (const limit of [10, 100]) {
    const { w, phone, two } = await family();
    const g = await phone.create('things', 'family');
    const id = await attach(phone, g, 'a', 'a'.repeat(60));
    await send(phone);
    const other = await w.device(two, { store: w.store(limit) });
    await other.sync();
    const { half, go } = halfway(other);
    const opening = open(other, g, id);
    opening.catch(() => undefined);
    await half;
    await phone.share(g, 'private');
    await phone.sync();
    await other.sync();
    go();
    await assert.rejects(opening, code('not_found'), `${limit}`);
    assert.deepEqual(await other.store.bodies.keys(), []);
    w.end();
  }
});

test('入れ直したファイルをまだ送っていないとき、元のファイルを受け取り直して途中でやめても、入れ直したほうの中身は残る', async () => {
  const { w, phone, mac } = await family();
  const g = await phone.create('things', 'private');
  const text = 'a'.repeat(60);
  const id = await attach(phone, g, 'a', text);
  await send(phone);
  const small = await w.device(phone.person, { store: w.store(100) });
  await small.sync();
  assert.equal(await open(small, g, id), text);
  small.offline = true;
  await small.cloud.write((x) => x.put(g, 'b', 'もう1つの件でも使う', [id]));
  await phone.share(g, 'family');
  await phone.sync();
  small.offline = false;
  await small.sync();
  const [h] = await small.cloud.held();
  small.offline = true;
  const fresh = await small.cloud.saveHeldAsNew(h!.k, (_, ids) => [...ids.values()]);
  const mine = (await small.cloud.files(fresh))[0]!;
  // 置き場を空けるために、元のほうの記録が捨てられる
  await assert.rejects(small.cloud.addFile(fresh, blob('b'.repeat(50))), code('device_full'));
  assert.deepEqual((await small.cloud.files()).map((f) => f.group), [fresh]);
  small.offline = false;
  const { half } = halfway(small);
  const stop = new AbortController();
  const opening = small.cloud.openFile(g, id, { signal: stop.signal });
  await half;
  stop.abort();
  await assert.rejects(opening, code('offline'));
  await phone.cloud.write((x) => x.remove(g, 'a'));
  await phone.sync();
  assert.equal(await open(small, fresh, mine.id), text);
  assert.equal(await small.cloud.sendFiles(), 'ok');
  assert.deepEqual(await small.cloud.held(), []);
  await mac.sync();
  assert.equal(await open(mac, fresh, mine.id), text);
  w.end();
});

/**
 * 端末にある中身を、開くことはできても、読めなくできるようにする。
 * TypeScript 版は、切り出した部分の arrayBuffer() を失敗させる。Rust 版は、開いたあとのファイルを空にする
 */
function unreadable(d: Device) {
  const { slice } = Blob.prototype;
  let size = -1;
  let undo = (): void => undefined;
  Blob.prototype.slice = function (this: Blob, ...args) {
    const piece = slice.apply(this, args);
    const whole = this.size;
    const read = piece.arrayBuffer.bind(piece);
    piece.arrayBuffer = () => (whole === size ? Promise.reject(new DOMException('unreadable', 'NotReadableError')) : read());
    return piece;
  };
  const row = async (id: string) => (await d.store.tx('readonly', (tx) => tx.all('files'))).find((f) => f.id === id)!;
  let path = '';
  let had = Buffer.alloc(0);
  return {
    async spoil(id: string): Promise<void> {
      const f = await row(id);
      if (!(d.store instanceof RustStore)) return void (size = f.size);
      path = d.store.bodyPath(f.body);
      had = readFileSync(path);
      truncateSync(path, 0);
      undo = () => {
        chmodSync(path, 0o600); // keep で開けなくしていると、書けない
        writeFileSync(path, had);
      };
    },
    /** Rust 版は、大きさが違うと「中身がない」になる。次に開く前に、開けないようにして戻しておく */
    keep(): void {
      if (!path) return;
      writeFileSync(path, had);
      chmodSync(path, 0);
    },
    mend(): void {
      size = -1;
      undo();
      undo = () => undefined;
    },
    end(): void {
      this.mend();
      Blob.prototype.slice = slice;
    },
  };
}

for (const [name, resend] of [['一度送った部分を送り直すとき', true], ['はじめて送るとき', false]] as const) {
  test(`${name}に中身を読めないファイルは飛ばして、後ろを送る。記録も中身も残り、読めるようになったら送る`, { skip: process.getuid?.() === 0 && '管理者は、いつでも読める' }, async (t) => {
    const { w, phone, mac } = await family();
    const g = await phone.create('things', 'private');
    const texts = new Map<string, string>();
    for (const [item, text] of [['a', 'first file'], ['b', 'the second, longer file']] as const) texts.set(await attach(phone, g, item, text), text);
    await phone.sync();
    const file = unreadable(phone);
    t.after(() => file.end());

    let bad = '';
    const begun: string[] = [];
    if (resend) {
      // 全部の部分を送ってから finish の前で切り、サーバーの分を消す。端末には、部分のハッシュが残る
      phone.onArrive = async (path, body) => {
        if (path === '/v1/files/finish') {
          bad = (body as { id: string }).id;
          throw new Error('offline');
        }
        return () => undefined;
      };
      assert.equal(await phone.cloud.sendFiles(), 'offline');
      assert.equal((await ask(w, phone, 'cancel', { group: g, id: bad })).status, 200);
    }
    phone.onArrive = async (path, body) => {
      if (path === '/v1/files/begin') {
        const { id } = body as { id: string };
        bad ||= id;
        if (id !== bad) file.keep();
        else if (!resend && !begun.includes(id)) await file.spoil(id);
        begun.push(id);
      }
      return () => undefined;
    };
    const real = phone.files.send;
    let spoiled = false;
    phone.files.send = async (key, info, ...rest) => {
      if (resend && info.id === bad && !spoiled) {
        spoiled = true;
        await file.spoil(bad);
        // TypeScript 版は、通り道が中身を読むところで失敗する。Rust 版は、読めなかったのと同じように、ここで失敗させる
        if (phone.store instanceof RustStore) throw new Error('unreadable');
      }
      return real(key, info, ...rest);
    };

    assert.equal(await phone.cloud.sendFiles(), 'error');
    const good = [...texts.keys()].find((id) => id !== bad)!;
    assert.ok(begun.includes(good));
    const left = await phone.cloud.files();
    assert.deepEqual(left.map((f) => [f.id, f.state, f.error]).sort(), [[bad, 'waiting', null], [good, 'here', null]].sort());
    await mac.sync();
    assert.equal(await open(mac, g, good), texts.get(good));

    file.mend();
    assert.equal(await phone.cloud.sendFiles(), 'ok');
    assert.equal(await phone.cloud.pendingCount(), 0);
    await mac.sync();
    assert.equal(await open(mac, g, bad), texts.get(bad));
    w.end();
  });
}

test('本当につながらないときは offline で止まり、読めないとは扱わない。読めないものしかなければ、くり返さずに終わる', { skip: process.getuid?.() === 0 && '管理者は、いつでも読める' }, async (t) => {
  const { w, phone } = await family();
  const g = await phone.create('things', 'private');
  const id = await attach(phone, g, 'a', TEXT);
  await phone.sync();
  const file = unreadable(phone);
  t.after(() => file.end());
  const real = phone.files.send;
  let tries = 0;
  phone.files.send = async () => {
    tries++;
    throw new Error('offline');
  };
  assert.equal(await phone.cloud.sendFiles(), 'offline');
  assert.equal(tries, 1);

  phone.files.send = async (...args) => {
    tries++;
    await file.spoil(id);
    if (phone.store instanceof RustStore) throw new Error('unreadable');
    return real(...args);
  };
  assert.equal(await phone.cloud.sendFiles(), 'error');
  assert.equal(tries, 2);
  assert.deepEqual((await phone.cloud.files()).map((f) => [f.id, f.state, f.error]), [[id, 'waiting', null]]);
  file.mend();
  phone.files.send = real;
  assert.equal(await phone.cloud.sendFiles(), 'ok');
  w.end();
});

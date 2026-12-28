import assert from 'node:assert/strict';
import { test } from 'node:test';
import { CloudError } from '../src/client/index.ts';
import { World } from './harness.ts';

const code = (want: string) => (e: unknown) => e instanceof CloudError && e.code === want;

test('控えなしで作り直しても、端末をつなぎ直せば、件、共有していた件、ファイルが戻る。つなぐ順番によらない', async () => {
  for (const order of [[0, 1, 2], [2, 1, 0], [1, 2, 0], [2, 0, 1]]) {
    const w = new World();
    const [one, two] = [w.person('one'), w.person('two')];
    const all = [await w.device(one), await w.device(one), await w.device(two)];
    const [phone, mac, other] = all as [typeof all[0], typeof all[0], typeof all[0]];
    const mine = await phone.create('notes', 'private');
    await phone.put(mine, 'a', 'ひみつ');
    const ours = await phone.create('notes', 'family');
    const file = await phone.cloud.addFile(ours, new Blob(['写真の中身です']));
    await phone.cloud.write((x) => x.put(ours, 'b', '写真', [file]));
    await phone.sync();
    assert.equal(await phone.cloud.sendFiles(), 'ok');
    for (const d of all) await d.sync();
    await other.put(ours, 'c', '家族が書いた');
    await other.sync();
    const theirs = await other.create('notes', 'family');
    await other.put(theirs, 'd', '相手の');
    await other.sync();
    for (const d of all) await d.sync();
    await mac.put(ours, 'b', '写真（直した）'); // まだ送っていない
    const before = await phone.view();

    w.rebuild();
    for (const d of all) {
      assert.equal(await d.cloud.sync(), 'unregistered');
      assert.equal(d.cloud.rebuilt, true);
      assert.ok(Object.keys(await d.view()).length > 0, '端末の中身は残っている');
    }
    for (const i of order) {
      await all[i]!.register();
      assert.equal(all[i]!.cloud.rebuilt, false);
      await all[i]!.sync();
      assert.equal(await all[i]!.cloud.sendFiles(), 'ok');
    }
    for (let i = 0; i < 2; i++) for (const d of all) await d.sync();
    // 共有は、持ち主がもう一度押す
    assert.deepEqual(await phone.cloud.blockedShares(), [ours]);
    assert.deepEqual(Object.keys(await other.view()), [`${theirs}/d`]);
    await phone.share(ours, 'family');
    await other.share(theirs, 'family');
    for (let i = 0; i < 2; i++) for (const d of all) await d.sync();
    const want = { ...before, [`${ours}/b`]: '写真（直した）' };
    assert.deepEqual(await phone.view(), want);
    assert.deepEqual(await mac.view(), want);
    delete want[`${mine}/a`];
    assert.deepEqual(await other.view(), want);
    assert.equal(w.app.db.get('SELECT 1 FROM people WHERE waiting = 1'), undefined);
    assert.equal(w.app.db.all('SELECT 1 FROM people').length, 2);
    // 前の版が使っていたファイルも、履歴から取り出せる
    const { versions } = await phone.cloud.history(ours, 'b');
    const kept = versions.find((v) => v.data === '写真')!;
    assert.equal(kept.files![0]!.missing, false);
    assert.equal(await (await mac.cloud.openFile(ours, file, { ref: kept.files![0]! })).text(), '写真の中身です');
    w.end();
  }
});

test('前の ID で人を戻せるのは、作り直し用の番号だけ。もうつないだ人の ID は使えない', async () => {
  const w = new World();
  const [one, two] = [w.person('one'), w.person('two')];
  const [phone, mac, other] = [await w.device(one), await w.device(one), await w.device(two)];
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'a', 'x');
  for (const d of [phone, mac, other]) await d.sync();
  w.rebuild();
  const { accounts, db } = w.app;

  // ふつうの番号では、端末の言う ID を見ない。端末の中身はそのまま
  const fresh = w.person('new');
  await assert.rejects(phone.cloud.register(accounts.issueCode(fresh)!.code, 'd'), code('wrong_person'));
  assert.equal(accounts.has(one), false);
  assert.deepEqual(await phone.view(), { [`${g}/a`]: 'x' });

  // 家族が先につなぐと、持ち主は「まだつないでいない人」になる
  await other.register();
  await other.sync();
  assert.deepEqual(db.all('SELECT id, name, waiting FROM people WHERE id = ?', one), [{ id: one, name: '', waiting: 1 }]);
  assert.equal(accounts.issueCode(one), null);
  assert.deepEqual((await other.cloud.me()).people.map((p) => p.id).sort(), [fresh, two].sort());
  assert.deepEqual(db.all('SELECT owner, scope FROM groups'), [{ owner: one, scope: 'private' }]);

  // 前のデータのない端末には使えない。番号は、まだ使える
  const again = accounts.issueRebuild('one', true);
  const empty = await w.device(two);
  await empty.cloud.forget();
  await assert.rejects(empty.cloud.register(again.code, 'd'), code('no_person'));
  await phone.cloud.register(again.code, 'd');
  assert.deepEqual(db.all('SELECT name, admin, waiting FROM people WHERE id = ?', one), [{ name: 'one', admin: 1, waiting: 0 }]);
  await assert.rejects(empty.cloud.register(again.code, 'd'), code('bad_code'));
  await phone.sync();
  assert.deepEqual(await phone.view(), { [`${g}/a`]: 'x' });

  // 2台目が作り直し用の番号を使っても、もう一度は作れない。ふつうの番号でつなぐ
  await assert.rejects(mac.cloud.register(accounts.issueRebuild('one').code, 'd'), code('person_exists'));
  await mac.cloud.register(accounts.issueCode(one)!.code, 'd');
  await mac.sync();
  assert.deepEqual(await mac.view(), { [`${g}/a`]: 'x' });
  w.end();
});

test('持ち主が端末を全部なくしていても、家族の端末から戻った分を、新しい端末で受け取れる', async () => {
  const w = new World();
  const [one, two] = [w.person('one'), w.person('two')];
  const [phone, other] = [await w.device(one), await w.device(two)];
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'a', 'x');
  for (const d of [phone, other]) await d.sync();
  w.rebuild();
  await other.register();
  await other.sync();
  w.app.accounts.addPerson('one', false, one);
  const fresh = await w.device(one);
  await fresh.sync();
  assert.deepEqual(await fresh.view(), { [`${g}/a`]: 'x' });
  w.end();
});

test('別のサーバーの印は、そのデータを持つと言って登録した端末からだけ受け取り、番号は大きすぎれば断る', async () => {
  const w = new World();
  const one = w.person('one');
  const phone = await w.device(one);
  await phone.sync();
  const sync = (token: string) => w.call('/v1/sync', phone.key, { token, tab: null, now: w.now, ops: [] });
  const forged = (high: number) => `boot:1:${high}:0:device:${one}:${'x'.repeat(43)}`;
  assert.equal(sync(forged(5)).status, 400);
  assert.equal(w.call('/v1/recover', phone.key, { token: forged(5), tab: null, groups: [], items: [] }).status, 409);

  const { code } = w.app.accounts.issueCode(one)!;
  const { key } = w.call('/v1/register', null, { code, name: 'd', person: null, servers: ['another'] }).body as { key: string };
  phone.key = key;
  assert.deepEqual(sync(forged(5)).body, { status: 'rewound' });
  assert.equal(sync(forged(2 ** 52)).status, 200);
  assert.equal(sync(forged(2 ** 52 + 1)).status, 400);
  assert.equal(sync(forged(5).replace(one, 'somebody-else')).status, 400);
  // 印が合っていても、名乗った番号より先の版は受け取らない
  const seq = () => w.app.db.get<{ value: number }>("SELECT value FROM meta WHERE key = 'seq'")!.value;
  const group = `${one}.${'g'.repeat(20)}`;
  const item = { group, id: 'a', deleted: false, data: 1, ver: 'v', was: null, stamp: 1, rev: 1, scope: 'private' };
  const send = (born: number) => (w.call('/v1/recover', key, {
    token: forged(5), tab: null, groups: [{ group, service: 'notes', scope: 'private', stamp: 1, rev: 1 }], items: [{ ...item, born }],
  }).body as { items: string[] }).items[0];
  assert.equal(send(seq() + 100), 'invalid');
  assert.equal(send(3), 'ok');
  w.end();
});

test('作り直したサーバーと1回も同期しないまま、もう一度登録し直しても、作り直しが続いても、端末の中身が戻る', async () => {
  for (const again of [0, 1, 2]) {
    const w = new World();
    const [one, two] = [w.person('one'), w.person('two')];
    const [phone, other] = [await w.device(one), await w.device(two)];
    const g = await phone.create('notes', 'family');
    await phone.put(g, 'a', 'x');
    for (const d of [phone, other]) await d.sync();
    for (let i = 0; i <= again; i++) {
      w.rebuild();
      await phone.register();
      // 外してから、登録し直す
      w.app.accounts.removeDevice(w.app.accounts.devices(one)[0]!.id, null);
      await phone.register();
    }
    await phone.sync();
    assert.deepEqual(await phone.view(), { [`${g}/a`]: 'x' });
    assert.equal(w.app.db.all('SELECT 1 FROM items').length, 1);
    await other.register();
    await other.sync();
    w.end();
  }
});

test('作り直したあと、見つかった前のサーバーの控えに戻しても、見ていない版を、消したり、見て書き直したことにしたりしない', async () => {
  for (const [what, scope] of [['消す', 'family'], ['書く', 'family'], ['先に消す', 'family'], ['消す', 'private'], ['書く', 'private'], ['先に消す', 'private']] as const) {
    const w = new World();
    const one = w.person('one');
    const [phone, mac] = [await w.device(one), await w.device(one)];
    const g = await phone.create('notes', scope);
    for (const d of [phone, mac]) await d.sync();
    await mac.put(g, 'a', 'mac の古い分'); // つながらないまま書いた
    await phone.put(g, 'a', 'phone の分');
    await phone.sync();
    const backup = w.backup();

    w.rebuild();
    await mac.register();
    await mac.sync();
    if (what === '先に消す') await mac.remove(g, 'a');
    w.now += 1000;
    w.restore(backup);
    await mac.register();
    if (what === '消す') await mac.remove(g, 'a');
    if (what === '書く') await mac.put(g, 'a', 'mac の新しい分');
    for (let i = 0; i < 2; i++) for (const d of [mac, phone]) await d.sync();
    const { versions } = await phone.cloud.history(g, 'a');
    const now = (await phone.view())[`${g}/a`];
    const kept = versions.find((v) => v.data === 'phone の分');
    if (what === '書く') {
      // 共有し直す前に書いた分は、家族には渡らず、「送れなかった分」に残る
      const stuck = (await mac.cloud.held()).map((h) => h.data);
      if (scope === 'private') assert.equal(now, 'mac の新しい分');
      else assert.deepEqual([now, stuck.includes('mac の新しい分')], ['phone の分', true]);
    } else if (now !== undefined) assert.equal(now, 'phone の分', what);
    // 「自分だけ」なら、作り直したあとに番号の付いた mac の版が、決まりの表のとおりに勝つ。phone の分は履歴に残る
    if (now !== 'phone の分') assert.ok(scope === 'private' && kept, `${what}：見ていない版が消えた`);
    w.end();
  }
});

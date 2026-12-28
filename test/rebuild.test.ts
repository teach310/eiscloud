import assert from 'node:assert/strict';
import { test } from 'node:test';
import { CloudError } from '../src/client/index.ts';
import { DAY, type Device, World, withFiles } from './harness.ts';

const YEAR = 365 * DAY * 1000;
/** 端末が覚えている登録 */
const me = (d: Device) => d.store.tx('readonly', async (tx) => (await tx.get('meta', 'me'))!.v as { person: string; secret: string });
const code = (want: string) => (e: unknown) => e instanceof CloudError && e.code === want;

test('控えなしで作り直しても、端末をつなぎ直せば、件、共有していた件、ファイルが戻る。つなぐ順番によらない', withFiles, async () => {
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

test('別のサーバーの印は、作り直したか戻したサーバーで、秘密で本人と確認できた端末からだけ受け取る', async () => {
  const w = new World();
  const [one, two] = [w.person('one'), w.person('two')];
  const phone = await w.device(one);
  await phone.sync();
  const sync = (token: string, key = phone.key) => w.call('/v1/sync', key, { token, tab: null, now: w.now, ops: [] });
  const forged = (high: number) => `boot:1:${high}:0:device:${one}:${'x'.repeat(43)}`;
  const secret = (await me(phone)).secret;
  const join = (person: string | null, mine: string | null, servers = ['another']): string => {
    const reply = w.call('/v1/register', null, { code: w.app.accounts.issueCode(one)!.code, name: 'd', person, secret: mine, servers });
    assert.equal(reply.status, 200);
    return (reply.body as { key: string }).key;
  };
  assert.equal(sync(forged(5)).status, 400);
  assert.equal(w.call('/v1/recover', phone.key, { token: forged(5), tab: null, groups: [], items: [] }).status, 409);
  // 作り直していないサーバーでは、本人でも
  assert.equal(sync(forged(5), join(one, secret)).status, 400);

  w.rebuild();
  await phone.register();
  assert.equal(sync(forged(5), join(null, null)).status, 400, '秘密を言わない');
  assert.equal(sync(forged(5), join(two, secret)).status, 400, 'ほかの人のデータ');
  assert.equal(sync(forged(5), join(one, secret, [])).status, 400, '前のサーバーがない');
  const key = join(one, secret);
  assert.deepEqual(sync(forged(5), key).body, { status: 'rewound' });
  assert.equal(sync(forged(5).replace(one, two), key).status, 400);
  assert.equal(sync(forged(2 ** 53 - 1), key).status, 200);
  assert.equal(sync(forged(2 ** 53), key).status, 400);
  w.end();
});

test('別のサーバーの印の番号が、ありえないほど先なら、サーバーの番号は進めない。正しい端末は断らない', async () => {
  const w = new World();
  const one = w.person('one');
  const [phone, mac] = [await w.device(one), await w.device(one)];
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'a', 'x');
  for (const d of [phone, mac]) await d.sync();
  const seq = () => w.app.db.get<{ value: number }>("SELECT value FROM meta WHERE key = 'seq'")!.value;
  const send = (high: number, born: number, ver = `v${born}`) => (w.call('/v1/recover', phone.key, {
    token: `boot:1:${high}:0:device:${one}:${'x'.repeat(43)}`, tab: null, groups: [{ group: g, service: 'notes', scope: 'private', stamp: 1, rev: 1 }],
    items: [{ group: g, id: ver, deleted: false, data: 1, ver, was: null, stamp: 1, rev: 1, scope: 'private', born }],
  }).body as { items: string[] }).items[0];
  w.rebuild();
  await phone.register();
  await phone.sync();
  // 印が合っていても、名乗った番号より先の版は受け取らない
  assert.equal(send(5, seq() + 100), 'invalid');
  assert.equal(send(5, 3), 'ok');
  // 数年先までは、時計が遅れた機械で作り直したのかもしれないので、進める
  const before = seq();
  send(before + 5 * YEAR, 4);
  assert.ok(seq() > before + 5 * YEAR && seq() < before + 8 * YEAR);
  // 境目（2^52、2112 年）より先の番号には合わせない。版は受け取る
  const next = seq();
  for (const high of [2 ** 52 + 1, 2 ** 53 - 1]) assert.equal(send(high, high), 'ok');
  assert.ok(seq() < next + 1000, '番号を使い切らされる');
  // 境目までなら合わせる。そのあとも、番号は 100 年分より多く残る
  assert.equal(send(2 ** 52, 2 ** 52), 'ok');
  assert.ok(seq() > 2 ** 52 && seq() < 2 ** 53 - 100 * YEAR);
  // そのあと控えなしで作り直しても、正しい端末は断られない
  await phone.sync();
  w.rebuild();
  for (const d of [mac, phone]) {
    await d.register();
    await d.sync();
  }
  await mac.sync();
  assert.equal((await mac.view())[`${g}/a`], 'x');

  // 時計が 60 年遅れた機械
  w.rebuild();
  w.now -= 60 * 365 * DAY;
  for (const d of [phone, mac]) {
    await d.register();
    await d.sync();
  }
  await phone.sync();
  assert.equal((await phone.view())[`${g}/a`], 'x');
  // 上で作った偽の版（中身は 1）は、番号が印と合わないので断られてよい
  for (const d of [phone, mac]) assert.deepEqual((await d.cloud.held()).filter((h) => h.data !== 1), []);
  await mac.put(g, 'a', 'y');
  for (const d of [mac, phone]) await d.sync();
  assert.equal((await phone.view())[`${g}/a`], 'y');
  w.end();
});

test('時計が何年遅れた機械で作り直しても、そのあとに書いた版は、ほかの端末の古い版に負けない', async () => {
  for (const late of [0, 5, 11, 60]) for (const scope of ['private', 'family'] as const) for (const fixed of ['つなぐ前に直る', 'つないだあとに直る'] as const) {
    const at = `${late}年 ${scope} ${fixed}`;
    const w = new World();
    const one = w.person('one');
    const [phone, mac] = [await w.device(one), await w.device(one)];
    const g = await phone.create('notes', scope);
    for (const id of ['a', 'b', 'c']) await phone.put(g, id, '古い');
    for (const d of [phone, mac]) await d.sync();
    const real = w.now;
    w.now -= late * 365 * DAY;
    w.rebuild();
    await phone.register();
    await phone.sync();
    await phone.put(g, 'a', '新しい');
    await phone.remove(g, 'b');
    await phone.remove(g, 'c');
    await phone.sync();
    await phone.put(g, 'c', '作り直した');
    await phone.sync();
    const fix = () => {
      w.now = real + DAY;
      w.app.close();
      w.reopen();
    };
    if (fixed === 'つなぐ前に直る') fix();
    await mac.register();
    for (let i = 0; i < 2; i++) for (const d of [mac, phone]) await d.sync();
    if (fixed === 'つないだあとに直る') fix();
    for (let i = 0; i < 2; i++) for (const d of [mac, phone]) await d.sync();
    for (const d of [phone, mac]) {
      assert.deepEqual(await d.view(), { [`${g}/a`]: '新しい', [`${g}/c`]: '作り直した' }, at);
      assert.deepEqual(await d.cloud.held(), [], at);
    }
    w.end();
  }
});

// 残る弱点。境目より先の番号には合わせないので、こうなる。直せたら、この試験と docs/design.md を直す
test('細工で番号を境目まで進められたあと、また控えなしで作り直すと、新しい版が古い版に負けるが、履歴から戻せる', async () => {
  for (const forged of [false, true]) {
    const w = new World();
    const [one, two] = [w.person('one'), w.person('two')];
    const [phone, mac, other] = [await w.device(one), await w.device(one), await w.device(two)];
    const g = await phone.create('notes', 'private');
    for (const d of [phone, mac, other]) await d.sync();
    w.rebuild();
    for (const d of [phone, mac, other]) await d.register();
    await other.sync();
    const push = { token: `boot:1:${2 ** 52}:0:device:${two}:${'x'.repeat(43)}`, tab: null, groups: [], items: [] };
    if (forged) assert.equal(w.call('/v1/recover', other.key, push).status, 200);
    await phone.sync();
    await phone.put(g, 'a', '古い');
    for (const d of [phone, mac]) await d.sync();

    w.rebuild();
    await phone.register();
    await phone.sync();
    await phone.put(g, 'a', '新しい');
    await phone.sync();
    await mac.register();
    for (let i = 0; i < 2; i++) for (const d of [mac, phone]) await d.sync();
    for (const d of [phone, mac]) assert.equal((await d.view())[`${g}/a`], forged ? '古い' : '新しい');
    if (forged) {
      const kept = async () => (await phone.cloud.history(g, 'a')).versions.some((v) => v.data === '新しい');
      assert.ok(await kept());
      w.now += 29 * DAY;
      w.app.room.sweep();
      assert.ok(await kept());
    }
    // 番号は残っていて、書き続けられる
    await mac.put(g, 'a', 'あとで');
    for (const d of [mac, phone]) await d.sync();
    assert.equal((await phone.view())[`${g}/a`], 'あとで');
    w.end();
  }
});

test('作り直しで、ほかの人の ID は名乗れない。ID を知っていても、秘密がなければ断る', async () => {
  for (const first of ['家族が先につないだ', '名乗る人が先', '控えから戻したあと'] as const) {
    const w = new World();
    const [a, b] = [w.person('a'), w.person('b')];
    const [ours, theirs] = [await w.device(a), await w.device(b)];
    const hidden = await theirs.create('notes', 'private');
    await theirs.put(hidden, 'x', 'bの秘密');
    const shared = await theirs.create('notes', 'family');
    await theirs.put(shared, 'y', '家族のもの');
    for (let i = 0; i < 2; i++) for (const d of [theirs, ours]) await d.sync();
    if (first === '控えから戻したあと') w.restore(w.backup());
    w.rebuild();
    const { accounts, db } = w.app;
    if (first === '家族が先につないだ') {
      await ours.register();
      await ours.sync();
    }
    const { secret } = await me(ours);
    const { code: again } = accounts.issueRebuild('a');
    for (const mine of [null, '', secret, 'x'.repeat(43), b]) {
      const reply = w.call('/v1/register', null, { code: again, name: 'd', person: b, secret: mine, servers: ['x'.repeat(32)] });
      assert.deepEqual([reply.status, reply.body], [409, { error: 'no_person' }]);
    }
    assert.equal(accounts.has(b), false);
    // 番号は使ったことにならず、本人はつなげる
    await theirs.cloud.register(again, 'd');
    await theirs.sync();
    assert.equal((await theirs.view())[`${hidden}/x`], 'bの秘密');
    if (first !== '家族が先につないだ') await ours.register();
    await ours.sync();
    assert.ok(!JSON.stringify(await ours.view()).includes('bの秘密'));
    assert.equal(db.all('SELECT 1 FROM people').length, 2);
    w.end();
  }
});

test('--id で引き継がれたあとに本物の端末が出てきても、「自分だけ」は渡らない。どの番号でつないでも断り、端末の中身は残る', async () => {
  for (const [how, waited] of [['ふつう', true], ['作り直し', true], ['ふつう', false], ['作り直し', false]] as const) {
    const w = new World();
    const [a, b] = [w.person('a'), w.person('b')];
    const [ours, theirs] = [await w.device(a), await w.device(b)];
    const hidden = await theirs.create('notes', 'private');
    await theirs.put(hidden, 'x', 'bの秘密');
    const shared = await theirs.create('notes', 'family');
    await theirs.put(shared, 'y', '家族のもの');
    for (let i = 0; i < 2; i++) for (const d of [theirs, ours]) await d.sync();
    w.rebuild();
    const from = w.replies.length;
    const { accounts, db } = w.app;
    await ours.register();
    if (waited) await ours.sync();
    accounts.addPerson('b', false, b);
    // a が、b の ID を受け取る
    const taken = await w.device(b);
    await taken.sync();
    if (waited) assert.deepEqual(await taken.view(), { [`${shared}/y`]: '家族のもの' });

    const view = await theirs.view();
    const devices = db.all('SELECT 1 FROM devices').length;
    const number = how === 'ふつう' ? accounts.issueCode(b)! : accounts.issueRebuild('b');
    await assert.rejects(theirs.cloud.register(number.code, 'd'), code(how === 'ふつう' ? 'person_taken' : 'person_exists'));
    assert.equal(await theirs.cloud.sync(), 'unregistered');
    assert.deepEqual(await theirs.view(), view);
    assert.equal(db.all('SELECT 1 FROM devices').length, devices);
    await taken.sync();
    assert.ok(!JSON.stringify(db.all('SELECT data FROM items')).includes('bの秘密'));
    assert.ok(!w.replies.slice(from).some((r) => r.text.includes('bの秘密')));
    // すでにいる人の ID では足せない
    assert.throws(() => accounts.addPerson('c', false, b));
    assert.throws(() => accounts.addPerson('c', false, a));

    // サーバーが言わなくても、端末は、受け取った秘密が違えば何も送らない
    const reply = w.app.accounts.issueCode(b)!;
    const { transport } = { transport: w.call.bind(w) };
    w.call = (path, key, body) => transport(path, key, path === '/v1/register' ? { ...(body as object), person: null, secret: null } : body);
    await assert.rejects(theirs.cloud.register(reply.code, 'd'), code('person_taken'));
    w.call = transport;
    assert.equal(await theirs.cloud.sync(), 'unregistered');
    assert.equal(db.all('SELECT 1 FROM devices').length, devices);
    w.end();
  }
});

test('--id で足しただけで、まだだれも引き継いでいないときに、本物の端末が出てきても断る。取り消して rebuild すれば、本人の中身が戻る', async () => {
  for (const [waited, opened] of [[true, 'code'], [true, 'rebuild'], [false, 'code'], [false, 'rebuild']] as const) {
    const w = new World();
    const [a, b] = [w.person('a'), w.person('b')];
    const [ours, theirs, second] = [await w.device(a), await w.device(b), await w.device(b)];
    const hidden = await theirs.create('notes', 'private');
    await theirs.put(hidden, 'x', 'bの秘密');
    const shared = await theirs.create('notes', 'family');
    await theirs.put(shared, 'y', '家族のもの');
    for (let i = 0; i < 2; i++) for (const d of [theirs, second, ours]) await d.sync();
    w.rebuild();
    const { accounts, db } = w.app;
    await ours.register();
    if (waited) await ours.sync();
    accounts.addPerson('b', false, b);
    const view = await theirs.view();
    const from = w.replies.length;
    const number = opened === 'code' ? accounts.issueCode(b)! : accounts.issueRebuild('b');
    await assert.rejects(theirs.cloud.register(number.code, 'd'), code(opened === 'code' ? 'person_taken' : 'person_exists'));
    assert.deepEqual(await theirs.view(), view);
    assert.deepEqual(db.all('SELECT 1 FROM devices WHERE person = ?', b), []);
    assert.equal(db.get<{ secret: string | null }>('SELECT secret FROM people WHERE id = ?', b)!.secret, null);

    // 引き継ぐ人に出してあった番号も、取り消すと使えない
    const heir = accounts.issueCode(b)!.code;
    const enter = () => w.call('/v1/register', null, { code: heir, name: 'd', person: null, secret: null, servers: [] }).status;
    assert.equal(accounts.cancelPerson(b), true);
    assert.equal(accounts.has(b), false);
    assert.equal(db.all('SELECT 1 FROM people WHERE id = ?', b).length, waited ? 1 : 0, '家族から届いたまとまりの持ち主は残す');
    assert.equal(enter(), 401);
    assert.equal(accounts.cancelPerson(b), false);
    await theirs.cloud.register(accounts.issueRebuild('b').code, 'd');
    await second.cloud.register(accounts.issueCode(b)!.code, 'd');
    assert.equal(enter(), 401);
    for (let i = 0; i < 2; i++) for (const d of [theirs, second, ours]) await d.sync();
    for (const d of [theirs, second]) assert.deepEqual(await d.view(), view);
    assert.ok(!w.replies.slice(from).some((r) => r.person === a && r.text.includes('bの秘密')));
    // だれかがつないだ人は、取り消せない
    for (const id of [a, b]) assert.equal(accounts.cancelPerson(id), false);
    assert.equal(accounts.has(b), true);
    w.end();
  }
});

test('引き継ぐ人が、自分のデータの残る端末に番号を入れて断られても、つないだことにはならず、取り消せる', async () => {
  for (const after of ['取り消す', '引き継ぐ'] as const) {
    const w = new World();
    const [a, b] = [w.person('a'), w.person('b')];
    const [ours, theirs] = [await w.device(a), await w.device(b)];
    const hidden = await theirs.create('notes', 'private');
    await theirs.put(hidden, 'x', 'bの秘密');
    const shared = await theirs.create('notes', 'family');
    await theirs.put(shared, 'y', '家族のもの');
    for (let i = 0; i < 2; i++) for (const d of [theirs, ours]) await d.sync();
    w.rebuild();
    const { accounts, db } = w.app;
    await ours.register();
    await ours.sync();
    accounts.addPerson('b', false, b);
    const wrong = accounts.issueCode(b)!.code;
    const [view, all] = [await ours.view(), db.all('SELECT * FROM people ORDER BY id')];
    await assert.rejects(ours.cloud.register(wrong, 'd'), code('wrong_person'));
    assert.deepEqual(db.all('SELECT * FROM people ORDER BY id'), all);
    assert.deepEqual(db.all('SELECT 1 FROM devices WHERE person = ?', b), []);
    // 端末は、前の登録のまま使える。番号は出し直す
    assert.equal(await ours.cloud.sync(), 'ok');
    assert.deepEqual(await ours.view(), view);
    assert.equal(w.call('/v1/register', null, { code: wrong, name: 'd', person: null, secret: null, servers: [] }).status, 401);
    if (after === '取り消す') {
      assert.equal(accounts.cancelPerson(b), true);
      await theirs.cloud.register(accounts.issueRebuild('b').code, 'd');
      await theirs.sync();
      assert.equal((await theirs.view())[`${hidden}/x`], 'bの秘密');
    } else {
      const heir = await w.device(b);
      await heir.sync();
      assert.deepEqual(await heir.view(), { [`${shared}/y`]: '家族のもの' });
      assert.equal(accounts.cancelPerson(b), false);
    }
    w.end();
  }
});

test('--id で引き継いだ人がつないだあとでも、空の場所からもう一度作り直せば、本人の中身が戻る', async () => {
  const w = new World();
  const [a, b] = [w.person('a'), w.person('b')];
  const [ours, theirs] = [await w.device(a), await w.device(b)];
  const g = await theirs.create('notes', 'private');
  await theirs.put(g, 'x', 'bの秘密');
  for (const d of [theirs, ours]) await d.sync();
  w.rebuild();
  await ours.register();
  w.app.accounts.addPerson('b', false, b);
  const taken = await w.device(b);
  await taken.sync();
  assert.equal(w.app.accounts.cancelPerson(b), false);
  await assert.rejects(theirs.cloud.register(w.app.accounts.issueCode(b)!.code, 'd'), code('person_taken'));

  w.rebuild();
  await theirs.cloud.register(w.app.accounts.issueRebuild('b').code, 'd');
  await theirs.sync();
  assert.deepEqual(await theirs.view(), { [`${g}/x`]: 'bの秘密' });
  await assert.rejects(taken.cloud.register(w.app.accounts.issueCode(b)!.code, 'd'), code('person_taken'));
  w.end();
});

test('--id で引き継いだ人も、もう一度作り直したときは、管理する人が --id で認めれば、端末の中身が戻る', async () => {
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
  const [fresh, mac] = [await w.device(one), await w.device(one)];
  await fresh.sync();
  await fresh.put(g, 'b', '引き継いだあと');
  for (const d of [fresh, mac]) await d.sync();

  w.rebuild();
  // 引き継いだ人の秘密は ID と合わないので、作り直し用の番号では戻せない
  await assert.rejects(fresh.cloud.register(w.app.accounts.issueRebuild('one').code, 'd'), code('no_person'));
  w.app.accounts.addPerson('one', false, one);
  for (const d of [fresh, mac]) {
    await d.cloud.register(w.app.accounts.issueCode(one)!.code, 'd');
    await d.sync();
  }
  assert.deepEqual(await mac.view(), { [`${g}/a`]: 'x', [`${g}/b`]: '引き継いだあと' });
  await assert.rejects(phone.cloud.register(w.app.accounts.issueCode(one)!.code, 'd'), code('person_taken'));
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

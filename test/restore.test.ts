import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DAY, type Device, MIN, World } from './harness.ts';

const settle = async (...ds: Device[]) => {
  for (let i = 0; i < 2; i++) for (const d of ds) await d.sync();
};
const assertNoSecret = (w: World, person: string) => {
  for (const r of w.replies) assert.ok(r.person !== person || !r.text.includes('SECRET'), `${r.path} に入っている`);
};
async function setup() {
  const w = new World();
  const one = w.person('one');
  const two = w.person('two');
  const phone = await w.device(one);
  const mac = await w.device(one);
  const other = await w.device(two);
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'old');
  await phone.put(g, 'y', 'removed later');
  await settle(phone, mac, other);
  return { w, one, two, phone, mac, other, g };
}

test('控えの時点に戻っても、端末のデータは消えず、足りない分がサーバーに戻る', async () => {
  for (const order of [[0, 1, 2], [2, 1, 0], [1, 2, 0]]) {
    const { w, phone, mac, other, g } = await setup();
    const saved = w.backup();
    await phone.put(g, 'x', 'new');
    await phone.remove(g, 'y');
    await phone.put(g, 'z', 'added');
    const g2 = await other.create('things', 'private');
    await other.put(g2, 'q', 'only on this device');
    await settle(phone, mac, other);
    const [mine, theirs] = [await phone.view(), await other.view()];
    w.restore(saved);
    w.now += MIN;
    await phone.put(g, 'late', 'written after');
    mine[`${g}/late`] = theirs[`${g}/late`] = 'written after';
    await settle(...order.map((i) => [phone, mac, other][i]!));
    const sorted = (v: object) => Object.entries(v).sort();
    for (const d of [phone, mac]) assert.deepEqual(sorted(await d.view()), sorted(mine));
    assert.deepEqual(sorted(await other.view()), sorted(theirs));
    // サーバーに戻っているので、新しい端末にも届く
    const fresh = await w.device(phone.person);
    await fresh.sync();
    assert.deepEqual(sorted(await fresh.view()), sorted(mine));
    w.end();
  }
});

test('控えのあとに「自分だけ」に戻して書いた分は、戻したサーバーにどの順でつないでも家族に見えない', async () => {
  for (const order of ['owner first', 'family first']) {
    const { w, two, phone, mac, other, g } = await setup();
    const saved = w.backup();
    await phone.share(g, 'private');
    await phone.put(g, 'x', 'SECRET');
    await phone.put(g, 'SECRET-id', 'SECRET');
    await settle(phone, mac, other);
    w.restore(saved);
    await settle(...(order === 'owner first' ? [phone, other, mac] : [other, phone, mac, other]));
    assert.deepEqual(await other.view(), {});
    assert.deepEqual(await mac.view(), { [`${g}/SECRET-id`]: 'SECRET', [`${g}/x`]: 'SECRET', [`${g}/y`]: 'removed later' });
    for (const r of w.replies) assert.ok(r.person !== two || !r.text.includes('SECRET'));
    w.end();
  }
});

test('控えのあとに共有したまとまりへ家族が書いた分も、持ち主より先につないでも失われない', async () => {
  const w = new World();
  const phone = await w.device(w.person('one'));
  const other = await w.device(w.person('two'));
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'mine');
  await settle(phone, other);
  const saved = w.backup();
  await phone.share(g, 'family');
  await settle(phone, other);
  await other.put(g, 'from-other', 'theirs');
  await other.sync(); // 持ち主の端末にはまだ届いていない
  w.restore(saved);
  await settle(other, phone);
  for (const d of [phone, other]) assert.deepEqual(await d.view(), { [`${g}/from-other`]: 'theirs', [`${g}/x`]: 'mine' });
  w.end();
});

test('送り直しと受け取り直しがどこで切れても、データは消えない', async () => {
  for (let cut = 1; cut < 14; cut++) {
    const { w, phone, g } = await setup();
    const saved = w.backup();
    await phone.cloud.write((x) => { for (let i = 0; i < 520; i++) x.put(g, `i${i}`, i); });
    await phone.sync();
    const before = await phone.view();
    w.restore(saved);
    let calls = 0;
    phone.fault = () => (++calls === cut ? 'drop_reply' : calls === cut + 2 ? 'drop_request' : 'none');
    for (let i = 0; i < 3; i++) {
      await phone.cloud.sync();
      assert.deepEqual(await phone.view(), before);
      await phone.reopen();
    }
    phone.fault = () => 'none';
    await phone.sync();
    assert.deepEqual(await phone.view(), before);
    assert.equal(w.app.db.get<{ n: number }>('SELECT count(*) AS n FROM items')!.n, 522);
    w.end();
  }
});

test('控えの時点では「自分だけ」だったまとまりを、家族の端末が持ったまま残さない', async () => {
  const w = new World();
  const phone = await w.device(w.person('one'));
  const other = await w.device(w.person('two'));
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'mine');
  await settle(phone, other);
  const saved = w.backup();
  await phone.share(g, 'family');
  await settle(phone, other);
  await phone.share(g, 'private');
  await phone.sync();
  w.restore(saved);
  await other.sync();
  assert.deepEqual([await other.groups(), await other.view(), await other.cloud.held()], [[], {}, []]);
  await settle(phone, other);
  assert.deepEqual(await other.groups(), []);
  assert.deepEqual(await phone.view(), { [`${g}/x`]: 'mine' });
  w.end();
});

test('戻したサーバーで別の端末が「家族」に切り替えていたら、「自分だけ」で書いてあった分は手元に残る', async () => {
  const { w, two, phone, mac, other, g } = await setup();
  await phone.share(g, 'private');
  await settle(phone, mac, other);
  const saved = w.backup();
  await phone.put(g, 'x', 'SECRET');
  await phone.sync(); // mac にはまだ届いていない
  w.restore(saved);
  w.now += MIN;
  await mac.share(g, 'family');
  await mac.sync();
  await settle(phone, other, mac);
  assert.equal((await other.view())[`${g}/x`], 'old');
  assert.deepEqual((await phone.cloud.held()).map((h) => [h.data, h.reason]), [['SECRET', 'scope_changed']]);
  for (const r of w.replies) assert.ok(r.person !== two || !r.text.includes('SECRET'));
  w.end();
});

test('返事が届かなかった変更を、戻したサーバーへ別の端末が先に戻していても、二重にならない', async () => {
  const { w, phone, mac, g } = await setup();
  const saved = w.backup();
  await phone.put(g, 'x', 'once');
  phone.fault = () => 'drop_reply';
  await phone.cloud.sync();
  phone.fault = () => 'none';
  await mac.sync();
  w.restore(saved);
  await mac.sync();
  await settle(phone, mac);
  assert.equal((await mac.view())[`${g}/x`], 'once');
  assert.deepEqual((await mac.cloud.history(g, 'x')).versions.map((v) => v.data), ['old']);
  w.end();
});

test('書いたあとに端末の時計が狂っても、戻したサーバーに新しいほうの版が戻る', async () => {
  const { w, phone, mac, g } = await setup();
  const saved = w.backup();
  await phone.put(g, 'x', 'newest');
  phone.skew = 30 * DAY; // 「30日前に書いた」ように見える
  await phone.sync();
  w.restore(saved);
  await settle(phone, mac);
  for (const d of [phone, mac]) assert.equal((await d.view())[`${g}/x`], 'newest');
  w.end();
});

test('控えのあとにはじめて家族へ渡したまとまりも、「自分だけ」に戻せば家族の端末から消える', async () => {
  const w = new World();
  const phone = await w.device(w.person('one'));
  const other = await w.device(w.person('two'));
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'shared');
  await phone.sync();
  const saved = w.backup(); // このあとサーバーに書き込みはなく、家族が受け取るだけ
  await other.sync();
  w.restore(saved);
  await phone.share(g, 'private');
  await phone.sync();
  await other.sync();
  assert.deepEqual([await other.groups(), await other.view()], [[], {}]);
  w.end();
});

test('戻したサーバーに、消す前に別の端末で書いた直しが先に届いていたら、消さずに残す', async () => {
  const { w, phone, mac, g } = await setup();
  const saved = w.backup();
  await mac.put(g, 'x', 'edited elsewhere'); // オフライン
  await phone.remove(g, 'x');
  await phone.sync();
  w.restore(saved);
  await settle(mac, phone);
  for (const d of [phone, mac]) assert.equal((await d.view())[`${g}/x`], 'edited elsewhere');
  w.end();
});

test('戻した時点で「自分だけ」のまとまりは、家族の端末からの送り直しで書き換わらない。書いた分は履歴に入る', async () => {
  const w = new World();
  const phone = await w.device(w.person('one'));
  const other = await w.device(w.person('two'));
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'mine');
  await settle(phone, other);
  const saved = w.backup();
  await phone.share(g, 'family');
  await settle(phone, other);
  await other.put(g, 'x', 'theirs');
  await other.sync();
  w.restore(saved);
  await other.sync();
  assert.equal(w.app.db.get<{ data: string }>('SELECT data FROM items')!.data, '"mine"');
  await settle(phone, other);
  assert.deepEqual((await phone.cloud.history(g, 'x')).versions.map((v) => v.data), ['theirs']);
  assert.deepEqual(await other.view(), await phone.view());
  w.end();
});

test('続けて2回、別の控えに戻しても消えない', async () => {
  const { w, phone, mac, g } = await setup();
  const first = w.backup();
  await phone.put(g, 'a', 1);
  await phone.sync();
  const second = w.backup();
  await phone.put(g, 'b', 2);
  await phone.sync();
  w.restore(second);
  await phone.put(g, 'c', 3);
  await phone.sync();
  w.restore(first);
  await settle(phone, mac);
  for (const d of [phone, mac]) {
    const v = await d.view();
    assert.deepEqual([v[`${g}/a`], v[`${g}/b`], v[`${g}/c`]], [1, 2, 3]);
  }
  w.end();
});

test('長くオフラインだった端末が、戻したサーバーにつないでも、消えたものは生き返らない', async () => {
  const { w, phone, mac, g } = await setup();
  await phone.remove(g, 'y');
  await phone.sync(); // mac は消えたことを知らない
  w.now += 60 * DAY;
  w.app.room.sweep();
  const saved = w.backup();
  await phone.put(g, 'z', 'later');
  await phone.sync();
  w.restore(saved);
  await settle(mac, phone, mac);
  for (const d of [phone, mac]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'old', [`${g}/z`]: 'later' });
  w.end();
});

test('戻したサーバーで先に消されても、失われていた直しは残る', async () => {
  const { w, phone, mac, g } = await setup();
  const saved = w.backup();
  await phone.put(g, 'x', 'edited');
  await phone.sync();
  w.restore(saved);
  w.now += MIN;
  await mac.remove(g, 'x');
  await mac.sync();
  await settle(phone, mac);
  assert.equal((await mac.view())[`${g}/x`], 'edited');
  w.end();
});

test('控えのあとに登録した端末は、登録し直せば、持っているデータごと戻る', async () => {
  const { w, one, two, phone, other, g } = await setup();
  const saved = w.backup();
  const tablet = await w.device(one);
  await tablet.sync();
  await tablet.put(g, 'x', 'from tablet');
  await tablet.sync();
  w.restore(saved);
  assert.equal(await tablet.cloud.sync(), 'unregistered');
  assert.equal((await tablet.view())[`${g}/x`], 'from tablet');
  // 別の人として登録し直すことはできない
  await assert.rejects(tablet.cloud.register(w.app.accounts.issueCode(two)!.code, 'x'), { code: 'wrong_person' });
  assert.equal(w.app.accounts.devices(two).length, 1);
  await tablet.register();
  await settle(tablet, phone, other);
  for (const d of [tablet, phone, other]) assert.equal((await d.view())[`${g}/x`], 'from tablet');
  w.end();
});

test('登録し直した家族の端末からも、「自分だけ」に戻したものが消える', async () => {
  const { w, phone, other, g } = await setup();
  w.app.accounts.removeDevice(w.app.accounts.devices(other.person)[0]!.id, null);
  assert.equal(await other.cloud.sync(), 'unregistered');
  await phone.share(g, 'private');
  await phone.sync();
  await other.register();
  await other.sync();
  assert.deepEqual(await other.view(), {});
  assert.deepEqual(await other.groups(), []);
  w.end();
});

test('サーバーが失っていないときは、送り直しを受け付けない。ふつうの再起動では送り直しも起きない', async () => {
  const { w, phone, mac, other, g } = await setup();
  w.restore(w.backup());
  const from = w.replies.length;
  await settle(phone, mac, other);
  assert.ok(!w.replies.slice(from).some((r) => r.path === '/v1/recover' || r.text.includes('rewound')));
  const token = (await phone.store.tx('readonly', (tx) => tx.get('meta', 'token')))!.v;
  const body = { token, tab: null, groups: [], items: [], drop: [], list: null };
  assert.equal(w.call('/v1/recover', phone.key, body).status, 409);
  assert.equal((await phone.view())[`${g}/x`], 'old');
  w.end();
});

test('控えのあとに消した・書き直した「自分だけ」の中身は、そのあと共有していても、戻したサーバーから家族に届かない', async () => {
  for (const who of ['消した端末', '消したあとに登録した端末', '消したことを知らない端末']) for (const between of [false, true]) {
    const w = new World();
    const one = w.person('one');
    const two = w.person('two');
    const phone = await w.device(one);
    const mac = await w.device(one);
    const other = await w.device(two);
    const g = await phone.create('notes', 'private');
    await phone.put(g, 'line', 'SECRET-LINE');
    await phone.put(g, 'memo', 'SECRET-MEMO');
    await settle(phone, mac, other);
    const saved = w.backup();
    if (who === '消したことを知らない端末') {
      await phone.put(g, 'memo', 'SECRET-MEMO-2');
      await settle(phone, mac);
    }
    await phone.remove(g, 'line');
    await phone.put(g, 'memo', 'clean');
    await phone.sync();
    const tablet = await w.device(one);
    await tablet.sync();
    w.now += MIN;
    await phone.share(g, 'family');
    await settle(phone, tablet, other);
    const never = () => {
      for (const r of w.replies) assert.ok(r.person !== two || !r.text.includes('SECRET'), `${who} ${r.path}`);
    };
    never();
    w.restore(saved);
    w.now += MIN;
    const first = { 消した端末: phone, 消したあとに登録した端末: tablet, 消したことを知らない端末: mac }[who]!;
    if (first === tablet) await tablet.register(); // 控えの時点では、まだ登録されていなかった
    if (between) first.afterReply = async () => other.sync(); // 送り直しの1往復ごとに、家族の端末がつなぐ
    await first.sync();
    first.afterReply = null;
    await settle(other, first, other, phone, other);
    if (first !== mac) await settle(mac);
    for (const d of [other, phone]) assert.deepEqual(await d.view(), { [`${g}/memo`]: 'clean' }, who);
    await other.cloud.trash();
    await other.cloud.history(g, 'memo');
    await other.cloud.history(g, 'line');
    never();
    w.end();
  }
});

test('戻したサーバーへ別の端末が送り直した「自分だけ」の中身は、まだ見ていない画面から共有しても、家族に届かない', async () => {
  const { w, phone, mac, other, g } = await setup();
  await phone.share(g, 'private');
  await settle(phone, mac, other);
  const saved = w.backup();
  await phone.put(g, 'x', 'SECRET');
  await phone.sync();
  w.restore(saved);
  await mac.sync();
  await phone.sync(); // SECRET が戻る。mac はまだ見ていない
  assert.equal((await mac.view())[`${g}/x`], 'old');
  await mac.share(g, 'family');
  await settle(mac, other);
  assert.deepEqual(await other.view(), {});
  assert.deepEqual(await mac.cloud.blockedShares(), [g]);
  assert.equal((await mac.view())[`${g}/x`], 'SECRET');
  // 中身を見てから、もう一度押せば共有される
  await mac.share(g, 'family');
  await settle(mac, other);
  assert.equal((await other.view())[`${g}/x`], 'SECRET');
  w.end();
});

test('控えのあとの共有を戻すとき、戻したサーバーに見ていない中身が入っていたら、「自分だけ」のままにする', async () => {
  const { w, phone, mac, other, g } = await setup();
  await phone.share(g, 'private');
  await settle(phone, mac, other);
  const saved = w.backup();
  await phone.share(g, 'family');
  await phone.sync();
  w.restore(saved);
  await mac.put(g, 'x', 'SECRET');
  await mac.sync();
  await settle(phone, other);
  assert.deepEqual(await other.view(), {});
  assert.deepEqual(await phone.cloud.blockedShares(), [g]);
  w.end();
});

test('返事が届かなかった自分の書き込みを、別の端末が先に戻していても、消せば消える。そのあと共有しても家族に届かない', async () => {
  const { w, phone, mac, other, g } = await setup();
  await phone.share(g, 'private');
  await settle(phone, mac, other);
  const saved = w.backup();
  await phone.put(g, 'secret', 'SECRET');
  phone.fault = () => 'drop_reply';
  assert.equal(await phone.cloud.sync(), 'offline');
  phone.fault = () => 'none';
  await mac.sync();
  w.restore(saved);
  await mac.sync();
  await phone.remove(g, 'secret');
  await phone.share(g, 'family');
  await settle(phone, mac, other);
  for (const d of [phone, mac, other]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'old', [`${g}/y`]: 'removed later' });
  assert.deepEqual((await other.cloud.trash()).items, []);
  w.end();
});

test('戻したサーバーで一度消された件を古い版が生き返らせても、新しい版が届けばそちらになる。共有しても書き直す前の中身は出ない', async () => {
  const { w, one, phone, mac, other, g } = await setup();
  const pc = await w.device(one);
  await phone.share(g, 'private');
  await settle(phone, mac, pc, other);
  const saved = w.backup();
  await phone.put(g, 'x', 'SECRET');
  await phone.sync();
  await mac.sync();
  await phone.put(g, 'x', 'rewritten');
  await phone.sync();
  w.restore(saved);
  await phone.put(g, 'x', 'rewritten again');
  w.now += DAY;
  await pc.remove(g, 'x');
  await pc.sync();
  await mac.sync(); // 消した人が見ていない直しなので、SECRET が生き返る
  assert.equal((await mac.view())[`${g}/x`], 'SECRET');
  await phone.share(g, 'family');
  await settle(phone, mac, pc, other);
  for (const d of [phone, mac, pc, other]) assert.equal((await d.view())[`${g}/x`], 'rewritten again');
  assertNoSecret(w, other.person);
  w.end();
});

test('控えのあとに消し、また書いた件は、消したことだけを知る端末が先につないでも残る', async () => {
  const { w, one, phone, mac, g } = await setup();
  const saved = w.backup();
  await mac.remove(g, 'x');
  await settle(mac, phone);
  const fresh = await w.device(one);
  await fresh.sync();
  await phone.put(g, 'x', 'back');
  await phone.sync();
  w.restore(saved);
  await fresh.register();
  await fresh.sync();
  assert.equal((await fresh.view())[`${g}/x`], undefined);
  await settle(phone, fresh, mac);
  for (const d of [phone, fresh, mac]) assert.equal((await d.view())[`${g}/x`], 'back');
  w.end();
});

test('家族の端末が先に送り直しても、控えのあとに消した「自分だけ」のころの中身は、共有を戻したあとに出てこない', async () => {
  const { w, phone, mac, other } = await setup();
  const g = await phone.create('things', 'private');
  await phone.put(g, 'x', 'SECRET');
  await settle(phone, mac, other);
  const saved = w.backup();
  await phone.put(g, 'x', 'rewritten');
  await phone.share(g, 'family');
  await settle(phone, other);
  await phone.remove(g, 'x');
  await phone.sync();
  w.restore(saved);
  await other.sync();
  await settle(phone, other, mac);
  for (const d of [phone, mac, other]) assert.deepEqual(await d.view('things'), {});
  assertNoSecret(w, other.person);
  w.end();
});

test('送り直しの窓口は、家族がほかの人のまとまりを足したり、件を差し込んだりするのに使えない', async () => {
  const { w, one, phone, other, g } = await setup();
  await phone.share(g, 'private');
  await settle(phone, other);
  const base = { stamp: 1, rev: 1 };
  const fake = `${one}.${'f'.repeat(32)}`;
  const real = (await other.store.tx('readonly', (tx) => tx.get('meta', 'token')))!.v as string;
  const phones = (await phone.store.tx('readonly', (tx) => tx.get('meta', 'token')))!.v as string;
  const parts = real.split(':');
  const forged = [
    'garbage', real, phones, // でたらめ、失われていない時点の印、ほかの人の印
    ['AAAAAAAAAAAA', ...parts.slice(1)].join(':'), // 世代だけを書き換えた印
    [...parts.slice(0, 2), String(Number(parts[2]) + 1e6), ...parts.slice(3)].join(':'), // 番号だけを進めた印
  ];
  const before = JSON.stringify([w.app.db.all('SELECT * FROM groups'), w.app.db.all('SELECT * FROM items'), w.app.db.all('SELECT * FROM versions')]);
  for (const token of forged) {
    const { status } = w.call('/v1/recover', other.key, {
      token, tab: null, list: 0, drop: [{ group: g, id: 'x' }],
      groups: [{ ...base, group: fake, service: 'notes', scope: 'family', open: true }],
      items: [
        { ...base, group: fake, id: 'm', ver: 'v1', deleted: false, data: 'FORGED', scope: 'family' },
        { ...base, group: g, id: 'inj', ver: 'v2', deleted: false, data: 'INJECTED', scope: 'family' },
      ],
    });
    assert.equal(status, 409);
  }
  assert.equal(JSON.stringify([w.app.db.all('SELECT * FROM groups'), w.app.db.all('SELECT * FROM items'), w.app.db.all('SELECT * FROM versions')]), before);
  w.end();
});

// ---- 返事の切れた書き込みが、控えから戻ったあとに2つの道で戻る場合 ----

test('「送れなかった分」を送り直したあとで、元の版が別の端末から戻っても、画面には1つだけ出る', async () => {
  for (const macFirst of [true, false]) {
    const { w, phone, mac, g } = await setup();
    await phone.share(g, 'private');
    await settle(phone, mac);
    await phone.put(g, 'x', 'once'); // 「自分だけ」のつもりで書く
    const saved = w.backup();
    phone.fault = () => 'drop_reply';
    await phone.cloud.sync(); // 届いたが、返事がない
    phone.fault = () => 'none';
    await mac.sync();
    w.restore(saved);
    w.now += MIN;
    const third = await w.device(phone.person);
    await third.sync();
    await third.share(g, 'family'); // 戻したサーバーで、別の端末が共有した
    await third.sync();
    await phone.sync();
    const [h] = await phone.cloud.held();
    assert.equal(h!.reason, 'scope_changed');
    const resend = async () => {
      await phone.cloud.resendHeld(h!.k, 'family');
      await phone.sync();
    };
    if (!macFirst) await resend();
    await settle(mac);
    if (macFirst) await resend();
    await settle(phone, mac, third);
    for (const d of [phone, mac, third]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'once', [`${g}/y`]: 'removed later' });
    w.end();
  }
});

test('「送れなかった分」を新しい件にしたあとで、元の版が持ち主の端末から戻ると、本人が作った写しと元の件が1つずつになる', async () => {
  const w = new World();
  const phone = await w.device(w.person('one'));
  const other = await w.device(w.person('two'));
  const g = await phone.create('notes', 'private');
  await settle(phone, other);
  const saved = w.backup();
  await phone.share(g, 'family');
  await settle(phone, other);
  await other.put(g, 'x', 'once');
  other.fault = () => 'drop_reply';
  await other.cloud.sync();
  other.fault = () => 'none';
  await phone.sync();
  w.restore(saved);
  await other.sync(); // 戻したサーバーでは、まだ「自分だけ」
  const [h] = await other.cloud.held();
  assert.equal(h!.reason, 'not_found');
  const fresh = await other.cloud.saveHeldAsNew(h!.k);
  await settle(other, phone, other);
  assert.deepEqual(await phone.view(), { [`${g}/x`]: 'once' });
  assert.deepEqual(Object.values(await other.view()), ['once', 'once']);
  assert.deepEqual(Object.keys(await other.view()).sort(), [`${fresh}/x`, `${g}/x`].sort());
  w.end();
});

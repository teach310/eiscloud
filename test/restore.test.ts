import assert from 'node:assert/strict';
import { test } from 'node:test';
import { LIMITS } from '../src/shared/protocol.ts';
import { DAY, type Device, MIN, World } from './harness.ts';

const settle = async (...ds: Device[]) => {
  for (let i = 0; i < 2; i++) for (const d of ds) await d.sync();
};
/** 控えのあとの共有は「自分だけ」で戻り、持ち主がもう一度押すまで家族には見えない */
async function shareAgain(owner: Device, other: Device, g: string): Promise<void> {
  assert.deepEqual(await owner.cloud.blockedShares(), [g]);
  assert.ok(!(await other.groups()).includes(g));
  await owner.share(g, 'family');
  await settle(owner, other);
  assert.deepEqual(await owner.cloud.blockedShares(), []);
}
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
  assert.deepEqual(await phone.view(), { [`${g}/from-other`]: 'theirs', [`${g}/x`]: 'mine' });
  await shareAgain(phone, other, g);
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
  await shareAgain(phone, other, g);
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
  const body = { token, tab: null, groups: [], items: [] };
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
    never();
    assert.deepEqual(await phone.view(), { [`${g}/memo`]: 'clean' }, who);
    await shareAgain(phone, other, g);
    assert.deepEqual(await other.view(), { [`${g}/memo`]: 'clean' }, who);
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
  await shareAgain(phone, other, g);
  await settle(mac, pc);
  for (const d of [phone, mac, pc, other]) assert.equal((await d.view())[`${g}/x`], 'rewritten again');
  assertNoSecret(w, other.person);
  w.end();
});

test('控えのあとに消し、また書いた件は、消した印を持つ端末が先につないでも残る', async () => {
  const { w, phone, mac, g } = await setup();
  const saved = w.backup();
  await mac.remove(g, 'x');
  await settle(mac, phone);
  await phone.put(g, 'x', 'back');
  await phone.sync();
  w.restore(saved);
  await mac.sync();
  assert.equal((await mac.view())[`${g}/x`], undefined);
  await settle(phone, mac);
  for (const d of [phone, mac]) assert.equal((await d.view())[`${g}/x`], 'back');
  w.end();
});

test('控えのあとに直してから消した件は、控えにある前の版が戻る。家族には、持ち主が見て押し直すまで見えない', async () => {
  for (const order of ['owner first', 'family first']) {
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
    await settle(...(order === 'owner first' ? [phone, other, mac] : [other, phone, mac, other]));
    for (const d of [phone, mac]) assert.deepEqual(await d.view('things'), { [`${g}/x`]: 'SECRET' });
    assert.deepEqual(await phone.cloud.blockedShares(), [g]);
    assert.deepEqual(await other.view('things'), {});
    await other.cloud.trash();
    await other.cloud.history(g, 'x');
    assertNoSecret(w, other.person);
    w.end();
  }
});

test('「消した」印は、送り直す順番がちがっても、消した版にだけ効く', async () => {
  for (const order of [[0, 1], [1, 0]]) {
    const { w, phone, mac, g } = await setup();
    const saved = w.backup();
    await phone.put(g, 'made', 'v1'); // 控えにはない件
    await settle(phone, mac);
    await phone.remove(g, 'made');
    await phone.remove(g, 'y');
    await phone.sync(); // mac は、消したことを知らない
    w.restore(saved);
    await settle(...order.map((i) => [phone, mac][i]!));
    for (const d of [phone, mac]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'old' });
    assert.deepEqual((await mac.cloud.trash()).items.map((v) => v.data).sort(), ['removed later', 'v1']);
    w.end();
  }
});

test('受け取りの途中で切れた端末が、戻したサーバーにつないでも、まだ受け取っていない件を消さない', async () => {
  for (const known of [true, false]) {
    const { w, one, phone, mac, other, g } = await setup();
    await phone.cloud.write((t) => { for (let i = 0; i < 1200; i++) t.put(g, `i${i}`, i); });
    await phone.share(g, 'private');
    await phone.share(g, 'family'); // 配る番号だけが後ろへ動く
    await settle(phone, mac, other);
    let saved = known ? '' : w.backup();
    const fresh = await w.device(one);
    if (known) saved = w.backup();
    await phone.put(g, 'x', 'edited');
    await phone.sync();
    let calls = 0;
    fresh.fault = () => (++calls > 1 ? 'drop_request' : 'none');
    assert.equal(await fresh.cloud.sync(), 'offline');
    fresh.fault = () => 'none';
    w.restore(saved);
    w.now += MIN;
    if (!known) await fresh.register(); // 控えの時点では、まだ登録されていなかった
    await settle(fresh, phone, mac, other);
    for (const d of [fresh, phone, mac, other]) assert.equal(Object.keys(await d.view()).length, 1202);
    assert.deepEqual((await phone.cloud.trash()).items, []);
    w.end();
  }
});

/** phone と mac が同じところから始まり、mac だけが SECRET を持ったまま、控えから2回戻す */
async function twice(press: boolean) {
  const w = new World();
  const one = w.person('one');
  const [phone, mac] = [await w.device(one), await w.device(one)];
  const other = await w.device(w.person('two'));
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'memo', 'plain');
  await settle(phone, mac, other);
  const [first, second] = [w.backup(), w.backup()];
  await mac.put(g, 'x', 'SECRET');
  await mac.sync(); // phone には届いていない。mac はこのあとスリープ
  w.restore(first);
  w.now += MIN;
  await phone.put(g, 'memo', 'plain 2');
  await phone.sync();
  if (press) await phone.share(g, 'family');
  w.restore(second);
  w.now += MIN;
  return { w, phone, mac, other, g };
}
test('控えから2回戻しても、1台だけが持つ件は消えない', async () => {
  const { w, phone, mac, g } = await twice(false);
  await settle(mac, phone, mac);
  for (const d of [phone, mac]) assert.deepEqual(await d.view(), { [`${g}/memo`]: 'plain 2', [`${g}/x`]: 'SECRET' });
  assert.deepEqual((await mac.cloud.trash()).items, []);
  w.end();
});

test('控えから戻す前に押した共有は、送り直しのどこで切れても、別の端末が割り込んでも、押し直すまで効かない', async () => {
  for (const cut of [false, true]) for (let at = 1; at <= 5; at++) {
    const { w, phone, mac, other, g } = await twice(true);
    let calls = 0;
    if (cut) phone.fault = () => (++calls > at ? 'drop_request' : 'none');
    else phone.afterReply = async () => void (++calls === at && (await mac.sync()));
    await phone.cloud.sync();
    phone.fault = () => 'none';
    phone.afterReply = null;
    w.now += 60 * MIN;
    await settle(mac, phone, other);
    assertNoSecret(w, other.person);
    assert.deepEqual(await phone.view(), { [`${g}/memo`]: 'plain 2', [`${g}/x`]: 'SECRET' });
    await shareAgain(phone, other, g);
    assert.deepEqual(await other.view(), await phone.view());
    w.end();
  }
});

test('控えのあとに家族として作ったまとまりは、どの端末が先に送り直しても「自分だけ」で戻り、押し直せば元どおりになる', async () => {
  for (const order of [[0, 1], [1, 0]]) {
    const { w, phone, mac, other } = await setup();
    const saved = w.backup();
    const g = await phone.create('things', 'family');
    await phone.put(g, 'a', 'mine');
    await settle(phone, other);
    await other.put(g, 'b', 'theirs');
    await other.sync(); // 持ち主の端末には、まだ届いていない
    w.restore(saved);
    await settle(...order.map((i) => [phone, other][i]!), phone);
    assert.deepEqual(await phone.view('things'), { [`${g}/a`]: 'mine', [`${g}/b`]: 'theirs' });
    assert.deepEqual(await other.view('things'), {});
    await shareAgain(phone, other, g);
    await mac.sync();
    for (const d of [mac, other]) assert.deepEqual(await d.view('things'), await phone.view('things'));
    w.end();
  }
});

test('家族の端末が持つ「消した」印では、戻したサーバーで「自分だけ」になっている件を消せない', async () => {
  const { w, phone, other } = await setup();
  const g = await phone.create('things', 'private');
  await phone.put(g, 'x', 'mine');
  await settle(phone, other);
  const saved = w.backup();
  await phone.share(g, 'family');
  await settle(phone, other);
  await other.remove(g, 'x');
  await other.sync(); // 持ち主の端末には、まだ届いていない
  w.restore(saved);
  await settle(other, phone);
  assert.deepEqual(await phone.view('things'), { [`${g}/x`]: 'mine' });
  w.end();
});

test('控えのあとに「自分だけ」にして、また家族にしたまとまりは、途中の状態を持つ端末があとから来ても「家族」のまま。途中の中身は出ない', async () => {
  const { w, phone, mac, other, g } = await setup();
  const saved = w.backup();
  await phone.share(g, 'private');
  await phone.put(g, 'x', 'SECRET');
  await settle(phone, mac);
  await phone.put(g, 'x', 'clean');
  await phone.share(g, 'family');
  await phone.sync(); // mac は「自分だけ」のころのまま
  w.restore(saved);
  await settle(phone, mac, other);
  assert.equal((await phone.cloud.groups('notes'))[0]!.scope, 'family');
  assert.equal((await other.view())[`${g}/x`], 'clean');
  assertNoSecret(w, other.person);
  w.end();
});

test('受け取り直しの途中で、消えたはずの「自分だけ」の件がまだ残っている端末から、家族に渡さない', async () => {
  const { w, one, phone, mac, other, g } = await setup();
  const saved = w.backup(); // このときは「家族」
  await phone.share(g, 'private');
  await phone.put(g, 'secret', 'SECRET');
  await settle(phone, mac);
  await phone.remove(g, 'secret');
  await phone.share(g, 'family');
  await phone.cloud.write((t) => { for (let i = 0; i < LIMITS.pageRows; i++) t.put(g, `i${i}`, i); });
  await phone.sync();
  w.app.accounts.removeDevice(w.app.accounts.devices(one)[1]!.id, null);
  assert.equal(await mac.cloud.sync(), 'unregistered');
  await mac.register(); // 登録し直したので、はじめから受け取り直す
  let calls = 0;
  mac.fault = () => (++calls > 2 ? 'drop_request' : 'none');
  assert.equal(await mac.cloud.sync(), 'offline');
  mac.fault = () => 'none';
  assert.deepEqual([(await mac.cloud.groups('notes'))[0]!.scope, (await mac.view())[`${g}/secret`]], ['family', 'SECRET']);
  w.restore(saved);
  await mac.register();
  await settle(mac, other);
  assertNoSecret(w, other.person);
  assert.ok((await mac.cloud.held()).some((h) => h.data === 'SECRET')); // 消えずに、手元に残る
  w.end();
});

test('受け取りの途中で押した共有は、押した画面より古い時点に戻ったサーバーで効かない', async () => {
  for (const when of ['before', 'between']) {
    const { w, phone, mac, other } = await setup();
    const g = await phone.create('things', 'private');
    await phone.put(g, 'x', 'SECRET');
    await settle(phone, mac, other);
    const saved = w.backup();
    await phone.put(g, 'x', 'clean');
    await phone.sync();
    await phone.cloud.write((t) => { for (let i = 0; i < LIMITS.pageRows; i++) t.put(g, `i${i}`, i); });
    await phone.sync();
    let calls = 0;
    mac.fault = () => (++calls > 1 ? 'drop_request' : 'none');
    assert.equal(await mac.cloud.sync(), 'offline'); // x は届いたが、全部は受け取っていない
    assert.equal((await mac.view('things'))[`${g}/x`], 'clean');
    await mac.remove(g, 'x');
    if (when === 'before') await mac.share(g, 'family');
    w.restore(saved);
    calls = 0;
    // 送り直しと、受け取り直しの1ページ目までは進める
    if (when === 'between') {
      mac.fault = () => (w.replies.at(-1)!.path === '/v1/recover' && ++calls > 4 ? 'drop_request' : 'none');
      await mac.cloud.sync();
      await mac.share(g, 'family');
    }
    mac.fault = () => 'none';
    await settle(mac, other);
    assertNoSecret(w, other.person);
    assert.deepEqual(await mac.cloud.blockedShares(), [g]);
    w.end();
  }
});

test('古い画面からの変更の返事で「自分だけ」の中身だけが先に届いた端末が、戻したサーバーから家族に渡さない', async () => {
  const { w, phone, mac, other, g } = await setup();
  const saved = w.backup(); // このときは「家族」
  const many = await phone.create('things', 'private');
  await phone.cloud.write((t) => { for (let i = 0; i < LIMITS.pageRows; i++) t.put(many, `i${i}`, i); });
  await phone.share(g, 'private');
  await phone.put(g, 'x', 'SECRET');
  await phone.sync();
  await mac.remove(g, 'x'); // mac の画面では、まだ「家族」の 'old'
  let calls = 0;
  mac.fault = () => (++calls > 1 ? 'drop_request' : 'none');
  assert.equal(await mac.cloud.sync(), 'offline'); // 返事で SECRET が届く。切り替えは、次のページにある
  mac.fault = () => 'none';
  assert.equal((await mac.view())[`${g}/x`], 'SECRET');
  w.restore(saved);
  await settle(mac, other, phone);
  assertNoSecret(w, other.person);
  for (const d of [mac, phone]) assert.equal((await d.view())[`${g}/x`], 'SECRET');
  w.end();
});

test('共有し直したまとまりを受け取る途中で切れた端末が、書き直す前の「自分だけ」の中身を、戻したサーバーから家族に渡さない', async () => {
  for (const synced of [true, false]) {
    const { w, phone, mac, other, g } = await setup();
    await phone.cloud.write((t) => { for (let i = 0; i < LIMITS.pageRows + 200; i++) t.put(g, `i${i}`, i); });
    await settle(phone, mac, other);
    const saved = w.backup(); // このときは「家族」
    await phone.share(g, 'private');
    await phone.put(g, 'x', 'SECRET');
    await settle(phone, mac, other);
    await phone.put(g, 'x', 'clean');
    await phone.share(g, 'family');
    await phone.sync();
    let calls = 0;
    mac.fault = () => (++calls > 1 ? 'drop_request' : 'none');
    assert.equal(await mac.cloud.sync(), 'offline'); // まとまりは「家族」になったが、x はまだ古い
    mac.fault = () => 'none';
    assert.deepEqual([(await mac.cloud.groups('notes'))[0]!.scope, (await mac.view())[`${g}/x`]], ['family', 'SECRET']);
    if (synced) await other.sync(); // 家族が、復元の直前まで同期していた場合
    w.restore(saved);
    w.now += MIN;
    await settle(mac, other);
    await other.cloud.history(g, 'x');
    assertNoSecret(w, other.person);
    assert.deepEqual((await mac.cloud.held()).map((h) => [h.data, h.reason]), [['SECRET', 'scope_changed']]);
    await settle(phone, other, mac);
    for (const d of [phone, mac, other]) assert.equal((await d.view())[`${g}/x`], 'clean');
    assertNoSecret(w, other.person);
    w.end();
  }
});

test('控えから戻して失われた新しい版を見て消すと、残っていた古い版も消え、ゴミ箱から戻せる。見ていない版は残る', async () => {
  for (const rewritten of [false, true]) {
    const w = new World();
    const one = w.person('one');
    const [phone, mac, tablet] = [await w.device(one), await w.device(one), await w.device(one)];
    const other = await w.device(w.person('two'));
    const g = await phone.create('notes', 'private');
    await phone.put(g, 'x', 'old');
    await settle(phone, mac, tablet, other);
    const saved = w.backup();
    await phone.put(g, 'x', 'SECRET new');
    await settle(phone, mac);
    w.restore(saved);
    w.now += MIN;
    await tablet.sync();
    if (rewritten) await tablet.put(g, 'x', 'unseen'); // mac の画面に出たことがない版
    await tablet.share(g, 'family');
    await settle(tablet, other);
    const left = rewritten ? 'unseen' : 'old';
    assert.deepEqual(await other.view(), { [`${g}/x`]: left });

    assert.deepEqual(await mac.view(), { [`${g}/x`]: 'SECRET new' });
    await mac.remove(g, 'x');
    await settle(mac, tablet, other);
    const want = rewritten ? { [`${g}/x`]: left } : {};
    for (const d of [mac, tablet, other]) assert.deepEqual(await d.view(), want);
    assert.deepEqual((await tablet.cloud.trash()).items.map((v) => v.data), rewritten ? [] : ['old']);
    assert.deepEqual((await mac.cloud.held()).map((h) => [h.data, h.reason]), [['SECRET new', 'scope_changed']]);
    assertNoSecret(w, other.person);
    w.end();
  }
});

test('控えから戻して送り直された版は、戻したあとの番号で、見たかを決める。見ていない版は、ほかの版を見て消しても残る', async () => {
  const w = new World();
  const one = w.person('one');
  const [phone, mac, tablet] = [await w.device(one), await w.device(one), await w.device(one)];
  const other = await w.device(w.person('two'));
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'old');
  await settle(phone, mac, tablet, other);
  const saved = w.backup();
  await tablet.put(g, 'x', 'unseen'); // mac の画面に出たことがない版。born は、mac が見る版より小さい
  await tablet.sync();
  w.now += MIN;
  await phone.put(g, 'x', 'SECRET new');
  await settle(phone, mac);
  w.restore(saved);
  w.now += MIN;
  await tablet.sync();
  await tablet.share(g, 'family'); // 「家族」にしておくと、mac の「自分だけ」のころの版は、いまの版にならない
  await settle(tablet, other);
  await mac.remove(g, 'x');
  await settle(mac, tablet, other);
  for (const d of [mac, tablet, other]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'unseen' });
  w.end();
});

test('送り直しの窓口は、家族がほかの人のまとまりを足したり、件を差し込んだりするのに使えない', async () => {
  const { w, one, phone, other, g } = await setup();
  await phone.share(g, 'private');
  await settle(phone, other);
  const base = { stamp: 1, rev: 1, born: 1 };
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
      token, tab: null,
      groups: [{ ...base, group: fake, service: 'notes', scope: 'family' }],
      items: [
        { ...base, group: fake, id: 'm', ver: 'v1', was: null, deleted: false, data: 'FORGED', scope: 'family' },
        { ...base, group: g, id: 'inj', ver: 'v2', was: null, deleted: false, data: 'INJECTED', scope: 'family' },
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
  await shareAgain(phone, other, g);
  assert.deepEqual(Object.values(await other.view()), ['once', 'once']);
  assert.deepEqual(Object.keys(await other.view()).sort(), [`${fresh}/x`, `${g}/x`].sort());
  w.end();
});

/** 書いた分を送らずに、受け取るだけにする。書いた分より前の同期の返事が、遅れて届いたときと同じ */
async function receiveOnly(d: Device): Promise<void> {
  const waiting = await d.store.tx('readwrite', async (tx) => {
    const all = await tx.all('outbox');
    for (const p of all) tx.del('outbox', p.k);
    return all;
  });
  await d.sync();
  await d.store.tx('readwrite', async (tx) => {
    for (const p of waiting) tx.put('outbox', p);
  });
}

test('控えから戻したあと、受け取っただけの端末が先に送り直した版を、その端末が見る前に押した削除で消さない', async () => {
  for (const mode of ['delete', 'put'] as const) {
    const w = new World();
    const one = w.person('one');
    const [phone, mac] = [await w.device(one), await w.device(one)];
    const g = await phone.create('notes', 'private');
    await settle(phone, mac);
    const saved = w.backup();
    // mac の画面に出ているのは、まだ送っていない自分の版だけ。phone の版は、受け取っても画面に出ない
    await mac.put(g, 'x', 'mine');
    w.now += MIN;
    if (mode === 'delete') await mac.remove(g, 'x');
    w.now += MIN;
    await phone.put(g, 'x', 'written by phone');
    await phone.sync();
    await receiveOnly(mac);
    w.restore(saved);
    await settle(mac, phone, mac);
    for (const d of [phone, mac]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'written by phone' }, mode);
    assert.deepEqual((await phone.cloud.history(g, 'x')).versions.map((v) => v.data), ['mine']);
    w.end();
  }
});

test('控えから戻したあとも、書いた端末が続けて直した分と消した分は、「見て書いた」と扱う', async () => {
  // 控えを取る時点と、続きを書く時点を変える
  for (const backup of ['書く前', '1つ目が届いたあと'] as const) for (const first of ['書いた端末', '別の端末'] as const) {
    for (const queue of [['put'], ['delete'], ['put', 'delete'], ['put', 'put']] as const) for (const when of ['返事の前', '返事のあと', '戻したあと'] as const) {
      const name = [backup, first, queue, when].join();
      const w = new World();
      const one = w.person('one');
      const [phone, mac] = [await w.device(one), await w.device(one)];
      const g = await phone.create('notes', 'private');
      await phone.put(g, 'x', 'v0');
      await settle(phone, mac);
      let saved = w.backup();
      const more = async () => {
        for (const [n, kind] of queue.entries()) await (kind === 'put' ? phone.put(g, 'x', `more${n}`) : phone.remove(g, 'x'));
      };
      await phone.put(g, 'x', 'v1');
      if (when === '返事の前') {
        // 1つ目を送ってから返事が届くまでの間に、続きを書く
        phone.afterReply = async () => {
          phone.afterReply = null;
          await more();
          phone.offline = true;
        };
        await phone.cloud.sync();
        phone.afterReply = null;
        phone.offline = false;
      } else await phone.sync();
      if (backup === '1つ目が届いたあと') saved = w.backup();
      if (when !== '返事の前') await mac.sync();
      else await receiveOnly(mac);
      await mac.put(g, 'other', 1); // 控えのあとの変更
      await mac.sync();
      if (when === '返事のあと') await more();
      w.restore(saved);
      if (when === '戻したあと') await more();
      await settle(...(first === '書いた端末' ? [phone, mac, phone] : [mac, phone, mac]));
      const last = queue.at(-1) === 'delete' ? {} : { [`${g}/x`]: `more${queue.length - 1}` };
      for (const d of [phone, mac]) assert.deepEqual(await d.view(), { [`${g}/other`]: 1, ...last }, name);
      const { versions } = await phone.cloud.history(g, 'x');
      assert.ok(versions.every((v) => !v.lost), `${name} 負けが増えた ${JSON.stringify(versions.map((v) => [v.data, v.lost]))}`);
      assert.deepEqual([await phone.cloud.held(), await phone.cloud.pendingCount()], [[], 0]);
      w.end();
    }
  }
});

test('隠した消した印より古い時刻で家族が書いた版が、いまの版になっても、書いたものはどれも戻せる', async () => {
  // 控えに戻す時点と、持ち主の別の端末が古い画面からすること
  for (const back of ['戻さない', '印の前', '印のあと', '家族が書いたあと'] as const) for (const act of ['put', 'delete', 'put と delete'] as const) for (const macSaw of ['共有中', '作り直した版'] as const) {
    const name = [back, act, macSaw].join();
    const { w, phone, mac, other, g } = await setup();
    let saved = w.backup();
    // 家族が、つながらない所で先に書く
    other.offline = true;
    await other.put(g, 'x', 'by family');
    w.now += 10 * MIN;
    await phone.share(g, 'private');
    await phone.put(g, 'x', 'SECRET');
    await phone.sync();
    if (macSaw === '作り直した版') await mac.sync();
    await phone.remove(g, 'x');
    await phone.share(g, 'family');
    await phone.sync();
    if (back !== '印の前') saved = w.backup();
    other.offline = false;
    await other.sync();
    const now = w.app.db.get<{ data: string; stamp: number }>("SELECT data, stamp FROM items WHERE id = 'x'")!;
    assert.equal(now.data, '"by family"');
    assert.ok(now.stamp < w.now - 9 * MIN); // 書いた時刻のまま
    if (back === '家族が書いたあと') saved = w.backup();
    // 持ち主の別の端末は、どちらも見ていない
    mac.offline = true;
    if (act !== 'delete') await mac.put(g, 'x', 'by mac');
    if (act !== 'put') await mac.remove(g, 'x');
    mac.offline = false;
    await phone.put(g, 'after', 1);
    await settle(phone, other);
    if (back !== '戻さない') w.restore(saved);
    await settle(mac, phone, other, mac);
    if ((await phone.cloud.blockedShares()).includes(g)) {
      await phone.share(g, 'family');
      await settle(phone, mac, other);
    }
    const live = Object.values(await phone.view());
    const past = (await phone.cloud.history(g, 'x')).versions.map((v) => v.data);
    const held = (await Promise.all([phone, mac, other].map((d) => d.cloud.held()))).flat().map((h) => h.data);
    const all = [...live, ...past, ...held];
    assert.ok(all.includes('by family'), `${name} 家族の版がない ${JSON.stringify(all)}`);
    if (act !== 'delete') assert.ok(all.includes('by mac'), `${name} 別の端末の版がない ${JSON.stringify(all)}`);
    // 見ていない版は、消えない
    if (act === 'delete' && macSaw === '共有中') assert.ok(live.includes('by family'), `${name} ${JSON.stringify(live)}`);
    assert.deepEqual(await mac.view(), await phone.view());
    assertNoSecret(w, other.person);
    w.end();
  }
});

test('家族の端末がオフラインの間に消し、「自分だけ」にしてから「家族」に戻しても、家族の画面に消した件が残らない。控えから戻しても生き返らない', async () => {
  for (const again of [false, true]) for (const days of [0, 31]) for (const pages of [3, 1000]) {
    const limits: { pageRows: number } = LIMITS;
    const { pageRows } = limits;
    limits.pageRows = pages;
    try {
      const { w, phone, mac, other, g } = await setup();
      const old = (await other.store.tx('readonly', (tx) => tx.itemsOf(g))).find((i) => i.id === 'x')!;
      other.offline = true;
      await other.put(g, 'z', 'mine');
      await phone.remove(g, 'x');
      await phone.share(g, 'private');
      await phone.sync();
      if (again) {
        await phone.put(g, 'x', 'SECRET');
        await phone.sync();
        await phone.remove(g, 'x');
      }
      await phone.share(g, 'family');
      await settle(phone, mac);
      other.offline = false;
      await settle(other, phone);
      const want = { [`${g}/y`]: 'removed later', [`${g}/z`]: 'mine' };
      for (const d of [phone, other]) assert.deepEqual(await d.view(), want);

      // 控えから戻したあと、古い画面のままの家族の端末が、消した版を送り直してくる
      w.now += days * DAY;
      w.app.room.sweep();
      const saved = w.backup();
      await phone.put(g, 'later', 1);
      await settle(phone, other);
      const token = (await other.store.tx('readonly', (tx) => tx.get('meta', 'token')))!.v;
      // 控えのあとに配られた番号。それより大きい、ありえない番号は断られる
      const high = Number(String(token).split(':')[2]);
      w.restore(saved);
      const { status, body } = w.call('/v1/recover', other.key, {
        token, tab: null, groups: [],
        items: [{ group: g, id: 'x', deleted: false, data: old.data, ver: old.ver, was: null, stamp: w.now, rev: high, born: high, scope: 'family' }],
      });
      assert.deepEqual([status, (body as { items: string[] }).items], [200, ['ok']]);
      await settle(phone, mac, other);
      for (const d of [phone, mac, other]) assert.ok(!(`${g}/x` in (await d.view())), `${again} ${days}`);
      assertNoSecret(w, other.person);
      w.end();
    } finally {
      limits.pageRows = pageRows;
    }
  }
});

test('控えのあとに作って消した件も、持ち主が送り直せば、家族が最後に見ていた版は生き返らない', async () => {
  const { w, phone, other, g } = await setup();
  const saved = w.backup();
  await phone.put(g, 'n', 'seen');
  await settle(phone, other);
  other.offline = true;
  await phone.share(g, 'private');
  await phone.put(g, 'n', 'SECRET');
  await phone.sync();
  await phone.remove(g, 'n');
  await phone.sync();
  w.restore(saved);
  await phone.sync();
  other.offline = false;
  await settle(other, phone);
  assert.ok(!(`${g}/n` in (await phone.view())));
  assertNoSecret(w, other.person);
  w.end();
});

test('隠した消した印がある件に、家族が、履歴に残る古い版を送り直しても、二重に入らず、生き返らない', async () => {
  const { w, phone, other, g } = await setup();
  const old = (await other.store.tx('readonly', (tx) => tx.itemsOf(g))).find((i) => i.id === 'x')!;
  await phone.put(g, 'x', 'newer');
  await phone.sync();
  await phone.remove(g, 'x');
  await phone.share(g, 'private');
  await phone.sync();
  await phone.share(g, 'family');
  await settle(phone, other);
  const saved = w.backup();
  await phone.put(g, 'later', 1);
  await settle(phone, other);
  const token = (await other.store.tx('readonly', (tx) => tx.get('meta', 'token')))!.v;
  const high = Number(String(token).split(':')[2]);
  w.restore(saved);
  w.call('/v1/recover', other.key, {
    token, tab: null, groups: [],
    items: [{ group: g, id: 'x', deleted: false, data: old.data, ver: old.ver, was: null, stamp: w.now, rev: high, born: high, scope: 'family' }],
  });
  await settle(phone, other);
  for (const d of [phone, other]) assert.ok(!(`${g}/x` in (await d.view())));
  assert.deepEqual((await other.cloud.history(g, 'x')).versions.map((v) => v.data), ['newer', 'old']);
  w.end();
});

test('戻す前にいまの版だったものは、だれも書いていなければ、何回戻しても、いまの版のまま', async () => {
  for (const at of ['直したあと', '印のあと'] as const) for (const late of [true, false]) for (const first of ['持ち主', '家族'] as const) for (const how of ['同じ控えに2回', '戻したあとの控えに戻す', '再起動'] as const) {
    const name = [at, late, first, how].join();
    const { w, phone, mac, other, g } = await setup();
    // 家族が先に書いても、届くのは最後
    other.offline = late;
    if (late) await other.put(g, 'x', 'latest');
    w.now += 10 * MIN;
    await phone.put(g, 'x', 'by owner');
    await phone.sync();
    let saved = w.backup();
    w.now += MIN;
    await phone.remove(g, 'x');
    await phone.share(g, 'private');
    await phone.sync();
    await phone.share(g, 'family');
    await phone.sync();
    if (at === '印のあと') saved = w.backup();
    other.offline = false;
    await other.sync();
    if (!late) await other.put(g, 'x', 'latest');
    await phone.put(g, 'after', 1);
    await settle(other, phone, mac);
    const before = await phone.view();
    assert.equal(before[`${g}/x`], 'latest');
    for (let times = 0; times < 2; times++) {
      w.restore(saved);
      w.now += 10 * MIN;
      await settle(...(first === '家族' ? [other, phone, mac] : [phone, mac, other]));
      assert.deepEqual(await phone.view(), before, `${name} ${times + 1}回`);
      if (how === '戻したあとの控えに戻す') saved = w.backup();
      if (how === '再起動') w.restore(w.backup());
    }
    // 戻したあとに書いた分とは、書いた時刻で比べる
    await mac.put(g, 'x', 'after restore');
    await settle(mac, phone, other);
    assert.equal((await phone.view())[`${g}/x`], 'after restore', name);
    w.end();
  }
});

test('控えのあとに消した件は、どの順でつないでも、いまの版か履歴に残り、「自分だけ」の間の版は家族に見えない', async () => {
  for (const mark of [false, true]) for (const via of ['そのまま消す', '自分だけにして消す', '書き直してから消す'] as const) for (const back of ['family', 'private'] as const) for (const first of ['家族', '持ち主', '持ち主の別の端末'] as const) for (const macSaw of [false, true]) {
    const name = [mark, via, back, first, macSaw].join();
    const { w, phone, mac, other, g } = await setup();
    if (mark) {
      // 控えに、前の消した印が残っている
      await phone.put(g, 'n', 'v0');
      await settle(phone, other);
      await phone.remove(g, 'n');
      await settle(phone, other);
    }
    if (back === 'private') await phone.share(g, 'private');
    await settle(phone, mac, other);
    const saved = w.backup();
    if (back === 'private') await phone.share(g, 'family');
    await phone.put(g, 'n', 'v1');
    await settle(phone, mac, other);
    other.offline = true;
    mac.offline = !macSaw;
    if (via !== 'そのまま消す') await phone.share(g, 'private');
    if (via === '書き直してから消す') await phone.put(g, 'n', 'SECRET');
    await phone.sync();
    if (macSaw) await mac.sync(); // 書き直した版を、画面に出したまま
    mac.offline = true;
    await phone.remove(g, 'n');
    await phone.sync();
    w.restore(saved);
    other.offline = mac.offline = false;
    await settle(...{ 家族: [other, phone, mac], 持ち主: [phone, other, mac], 持ち主の別の端末: [mac, phone, other] }[first]);
    // 消したことが、分からなくなることはある。書いたものは、なくならない
    const now = (await phone.view())[`${g}/n`];
    assert.deepEqual(await mac.view(), await phone.view(), name);
    assert.ok(now === 'v1' || (await phone.cloud.history(g, 'n')).versions.some((v) => v.data === 'v1'), name);
    assert.notEqual((await other.view())[`${g}/n`], 'SECRET', name);
    assertNoSecret(w, other.person);
    w.end();
  }
});

test('控えから戻したあとに届いた古い書き込みと、失われた新しい版は、どちらが先につないでも、書いた時刻で比べる', async () => {
  for (const older of ['失われた版', '戻したあとに届く版'] as const) for (const first of ['書いた端末', '別の端末'] as const) {
    const { w, phone, mac, g } = await setup();
    const saved = w.backup();
    mac.offline = true;
    if (older === '戻したあとに届く版') await mac.put(g, 'x', 'arrives late');
    w.now += 10 * MIN;
    await phone.put(g, 'x', 'lost');
    await phone.sync();
    w.now += 10 * MIN;
    if (older === '失われた版') await mac.put(g, 'x', 'arrives late');
    w.restore(saved);
    mac.offline = false;
    await settle(...(first === '書いた端末' ? [phone, mac] : [mac, phone]));
    const [win, lose] = older === '失われた版' ? ['arrives late', 'lost'] : ['lost', 'arrives late'];
    for (const d of [phone, mac]) assert.equal((await d.view())[`${g}/x`], win, `${older} ${first}`);
    assert.ok((await phone.cloud.history(g, 'x')).versions.some((v) => v.data === lose));
    w.end();
  }
});

test('「家族」にして番号が進んでも、オフラインで待っていた変更の勝ち負けは変わらない', async () => {
  for (const act of ['書く', '消す'] as const) for (const saw of ['いまの版', '前の版'] as const) for (const clock of [-MIN, MIN]) for (const loser of [false, true]) {
    const run = async (toggle: boolean) => {
      const { w, phone, mac, other, g } = await setup();
      await phone.put(g, 'x', 'v1');
      await settle(phone, mac, other);
      if (saw === '前の版') {
        w.now += 10 * MIN;
        await phone.put(g, 'x', 'v2');
        await phone.sync();
      }
      if (loser) {
        // 家族の古い時刻の書き込みが負けて、件の番号だけが進む
        other.skew = -20 * MIN;
        await other.put(g, 'x', 'loses');
        other.skew = 0;
        if (saw === 'いまの版') {
          await phone.put(g, 'x', 'v2');
          await settle(phone, mac);
        }
        await other.sync();
      }
      mac.offline = true;
      mac.skew = clock;
      w.now += MIN;
      if (act === '書く') await mac.put(g, 'x', 'pending');
      else await mac.remove(g, 'x');
      if (toggle) {
        for (const scope of ['private', 'family'] as const) {
          await phone.share(g, scope);
          await phone.sync();
        }
      }
      mac.offline = false;
      await settle(mac, phone, other);
      const seen = [await phone.view(), await mac.view(), await other.view()].map((v) => v[`${g}/x`] ?? null);
      const { versions } = await phone.cloud.history(g, 'x');
      const held = await mac.cloud.held();
      w.end();
      return [seen, versions.map((v) => [v.data, v.lost]), held.length];
    };
    const [plain, toggled] = [await run(false), await run(true)];
    assert.deepEqual(toggled, plain, [act, saw, clock, loser].join());
    if (saw === 'いまの版') assert.deepEqual(plain[0], Array(3).fill(act === '書く' ? 'pending' : loser ? 'loses' : null), [act, clock, loser].join());
  }
});

test('控えのあとに「家族」にして番号だけが進んだ件を送り直しても、履歴も負けた版も増えない', async () => {
  for (const loser of [false, true]) for (const edited of [false, true]) for (const days of [0, 40]) {
    const { w, phone, mac, other, g } = await setup();
    await phone.share(g, 'private');
    await phone.put(g, 'x', 'v1');
    await settle(phone, mac, other);
    if (loser) {
      mac.skew = -20 * MIN;
      await mac.put(g, 'x', 'loses');
      await phone.put(g, 'x', 'v2');
      await settle(phone, mac);
      mac.skew = 0;
    }
    const now = loser ? 'v2' : 'v1';
    const saved = w.backup();
    const list = async () => (await phone.cloud.history(g, 'x')).versions.map((v) => [v.data, v.lost]);
    const before = await list();
    await phone.share(g, 'family');
    await settle(phone, mac, other);
    mac.offline = other.offline = true;
    w.restore(saved);
    w.now += MIN;
    await phone.sync();
    if (edited) {
      await phone.put(g, 'x', 'after');
      await phone.sync();
      // 履歴が消えるほど、長くつながなかったときも
      w.now += days * DAY;
      w.app.room.sweep();
    }
    mac.offline = other.offline = false;
    await settle(mac, other, phone);
    const name = [loser, edited, days].join();
    assert.equal((await phone.view())[`${g}/x`], edited ? 'after' : now, name);
    assert.deepEqual(await list(), edited ? (days ? [] : [[now, false], ...before]) : before, name);
    w.end();
  }
});

test('忘れられて生き返った「消した件」は、消した記録のある控えに戻すと、控えのとおり消した件に戻り、ゴミ箱から戻せる', async () => {
  for (const scope of ['private', 'family'] as const) {
    const w = new World();
    const one = w.person('one');
    const [phone, mac] = [await w.device(one), await w.device(one)];
    const g = await phone.create('notes', scope);
    await settle(phone, mac);
    const empty = w.backup();
    await phone.put(g, 'x', '消した分');
    await settle(phone, mac);
    mac.offline = true;
    await phone.remove(g, 'x');
    await phone.sync();
    // 控えに中身がないので、消した記録だけが戻る
    w.restore(empty);
    w.now += MIN;
    await phone.sync();
    const saved = w.backup();
    // 同じ件を作り直してまた消すと、記録は新しい版のものに替わる。前の版を消したことは、もう分からない
    await phone.put(g, 'x', '作り直した分');
    await phone.sync();
    await phone.remove(g, 'x');
    await phone.sync();
    mac.offline = false;
    await settle(mac, phone);
    for (const d of [phone, mac]) assert.deepEqual(await d.view(), { [`${g}/x`]: '消した分' });

    w.restore(saved);
    w.now += MIN;
    await settle(phone, mac);
    for (const d of [phone, mac]) {
      assert.deepEqual(await d.view(), {});
      assert.deepEqual(await d.cloud.held(), []);
    }
    const { items } = await mac.cloud.trash();
    assert.deepEqual(items.map((v) => v.data), ['消した分']);
    await mac.cloud.restore(items[0]!, scope);
    await settle(mac, phone);
    assert.deepEqual(await phone.view(), { [`${g}/x`]: '消した分' });
    w.end();
  }
});

// 残る弱点（docs/design.md の「守れないこと」）。なくなりはしないので、履歴から戻せるところまで見る
test('続けて2回戻すと、書き直す前の版がいまの版になることがある。書き直した版は、どれも履歴にあって戻せる', async () => {
  for (const twice of [false, true]) {
    const w = new World();
    const [one, two] = [w.person('one'), w.person('two')];
    const [phone, mac, other] = [await w.device(one), await w.device(one), await w.device(two)];
    const g = await phone.create('notes', 'family');
    await settle(phone, mac, other);
    await phone.put(g, 'x', 'はじめ');
    await settle(phone, mac);
    // 同じ時点の控え。戻すと、そのファイルに書き足していくので、回数の分だけ取る
    const saved = [w.backup(), w.backup(), w.backup()];
    const back = () => {
      w.restore(saved.pop()!);
      w.now += MIN;
    };
    w.now += MIN;
    await phone.put(g, 'x', 'phone の書き直し'); // まだ送らない
    w.now += MIN;
    if (!twice) {
      await mac.put(g, 'x', 'mac の書き直し');
      await mac.sync();
    }
    w.now += MIN;
    await other.put(g, 'x', '見ないで書いた');
    back();
    if (twice) {
      await mac.put(g, 'x', 'mac の書き直し');
      await mac.sync();
      back();
    }
    // 見ないで書いた版が時刻で勝ち、それを見て消すと、「はじめ」が新しい番号でいまの版に戻る
    await other.remove(g, 'x');
    await other.sync();
    assert.deepEqual(await other.view(), { [`${g}/x`]: 'はじめ' });
    back();
    // phone の版に mac の版が時刻で勝ち、mac の版に「はじめ」が番号で勝つ
    for (let i = 0; i < 2; i++) await settle(phone, mac, other);
    for (const d of [phone, mac, other]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'はじめ' });
    const { versions } = await phone.cloud.history(g, 'x');
    assert.deepEqual(versions.map((v) => [v.data, v.lost]).sort(), [['mac の書き直し', false], ['phone の書き直し', true]]);
    for (const v of versions) {
      await phone.cloud.restore(v, 'family');
      await settle(phone, mac, other);
      for (const d of [phone, mac, other]) assert.deepEqual(await d.view(), { [`${g}/x`]: v.data });
    }
    w.end();
  }
});

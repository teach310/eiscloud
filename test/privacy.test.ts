import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { CloudError } from '../src/client/index.ts';
import { Device, World } from './harness.ts';

async function family() {
  const w = new World();
  const one = w.person('one');
  const two = w.person('two');
  return { w, one, two, phone: await w.device(one), mac: await w.device(one), other: await w.device(two) };
}
const code = (want: string) => (e: CloudError) => e.code === want;
/** その人への返事のどこにも、words が出てこない */
function assertNever(w: World, person: string, words: string[], since = 0): void {
  for (const r of w.replies.slice(since)) {
    if (r.person !== person) continue;
    for (const word of words) assert.ok(!r.text.includes(word), `${r.path} に ${word} が入っている`);
  }
}
const settle = async (...ds: Device[]) => {
  for (let i = 0; i < 2; i++) for (const d of ds) await d.sync();
};

test('「自分だけ」のデータは、中身も ID もサービス名も、家族への返事に入らない', async () => {
  const { w, one, two, phone, other } = await family();
  const g = await phone.create('diary', 'private');
  await phone.put(g, 'item-secret', 'SECRET1');
  await phone.sync();
  await phone.put(g, 'item-secret', 'SECRET2');
  await phone.remove(g, 'item-secret');
  await phone.put(g, 'item-second', 'SECRET3');
  await phone.sync();
  await other.sync();
  const ghost = `${one}.${'0'.repeat(32)}`;
  // ID を知っていて問い合わせても、存在しない場合とまったく同じ返事になる
  const ask = async (group: string, id: string) => {
    const from = w.replies.length;
    const base = { group, id, at: w.now, base: 0, baseVer: null };
    await other.cloud.history(group, id);
    w.call('/v1/sync', keyOf(other), {
      token: null, now: w.now, ops: [
        { ...base, uid: 'u1', kind: 'put', data: 1, scope: 'family' }, { ...base, uid: 'u2', kind: 'delete' },
        { ...base, uid: 'u3', kind: 'share', scope: 'family' }, { ...base, uid: 'u4', kind: 'group', service: 'diary', scope: 'family' },
        { ...base, uid: 'u5', kind: 'put', data: 1, scope: 'private' },
      ].map((o) => ({ ...o, uid: o.uid + (group === g ? 'a' : 'b') })),
    });
    return w.replies.slice(from).map((r) => r.text.replace(/"token":"[^"]*"/, '').replace(/"uid":"(u\d)[ab]"/g, '$1'));
  };
  assert.deepEqual(await ask(g, 'item-second'), await ask(ghost, 'item-second'));
  await other.cloud.trash();
  assertNever(w, two, ['SECRET', 'item-', 'diary', g]);
  w.end();
});
const keyOf = (d: Device): string => d.key;

test('共有したとき、「自分だけ」の間の前の版と、消した件は、家族に見えない', async () => {
  const { w, two, phone, other } = await family();
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'SECRET-draft');
  await phone.put(g, 'SECRET-id', 'SECRET-removed');
  await phone.sync();
  await phone.put(g, 'x', 'shown');
  await phone.remove(g, 'SECRET-id');
  await phone.sync();
  await phone.share(g, 'family');
  await settle(phone, other);
  assert.deepEqual(await other.view(), { [`${g}/x`]: 'shown' });
  assert.deepEqual((await other.cloud.history(g, 'x')).versions, []);
  assert.deepEqual((await other.cloud.history(g, 'SECRET-id')).versions, []);
  assert.deepEqual((await other.cloud.trash()).items, []);
  // 持ち主には見え、家族には見えていない版だと分かる
  assert.deepEqual((await phone.cloud.history(g, 'x')).versions.map((v) => [v.data, v.ownerOnly]), [['SECRET-draft', true]]);
  // 共有してからの版は、家族にも見える
  await phone.put(g, 'x', 'shown 2');
  await settle(phone, other);
  assert.deepEqual((await other.cloud.history(g, 'x')).versions.map((v) => v.data), ['shown']);
  assertNever(w, two, ['SECRET']);
  w.end();
});

test('「自分だけ」に戻すと、次の同期で家族の端末から消え、その後の変更は届かない', async () => {
  const { w, two, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'shared');
  await phone.put(g, 'y', 'shared too');
  await settle(phone, other);
  assert.equal(Object.keys(await other.view()).length, 2);
  await phone.share(g, 'private');
  await phone.put(g, 'x', 'SECRET');
  await phone.sync();
  await other.sync();
  assert.deepEqual(await other.view(), {});
  assert.deepEqual((await other.cloud.history(g, 'x')).versions, []);
  // 一度も渡していない端末には、見えなくなったことも言わない
  const from = w.replies.length;
  const late = await w.device(two);
  await late.sync();
  assertNever(w, two, [g], from);
  assertNever(w, two, ['SECRET']);
  w.end();
});

test('「見えなくなった」の返事が途中で切れても、次に必ず届く', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'shared');
  await settle(phone, other);
  await phone.share(g, 'private');
  await phone.sync();
  other.fault = () => 'drop_reply';
  await other.cloud.sync();
  await other.cloud.sync();
  other.fault = () => 'none';
  await other.sync();
  assert.deepEqual(await other.view(), {});
  w.end();
});

test('同じ端末の別のタブが先に進んでいたら、遅れて届いた古い返事で、消えたものを戻さない', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'shared');
  await phone.sync();
  const tab = new Device(w, other.person, { store: other.store });
  await tab.reopen();
  other.afterReply = async () => {
    other.afterReply = null;
    await phone.share(g, 'private');
    await phone.sync();
    await tab.sync();
  };
  await other.sync();
  assert.deepEqual([await other.groups(), await other.view()], [[], {}]);
  w.end();
});

test('家族→自分だけ→家族の間に消した件が、家族の端末に残らない', async () => {
  const { w, two, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'one');
  await phone.put(g, 'y', 'two');
  await settle(phone, other);
  await phone.share(g, 'private');
  await phone.remove(g, 'x');
  await phone.put(g, 'z', 'SECRET');
  await phone.sync();
  await phone.remove(g, 'z');
  await phone.share(g, 'family');
  await settle(phone, other);
  assert.deepEqual(await other.view(), { [`${g}/y`]: 'two' });
  assertNever(w, two, ['SECRET']);
  w.end();
});

test('共有の切り替えは、何ページにも分かれて届いても、一部だけが見えることはない', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('notes', 'private');
  await phone.cloud.write((x) => { for (let i = 0; i < 1300; i++) x.put(g, `i${i}`, i); });
  await phone.sync();
  await other.sync();
  await phone.share(g, 'family');
  await phone.sync();
  const seen = new Set<number>();
  let calls = 0;
  other.fault = () => (++calls % 2 === 0 ? 'drop_request' : 'none'); // 1ページごとに切れる
  other.cloud.onChange(() => void other.view().then((v) => seen.add(Object.keys(v).length)));
  for (let i = 0; i < 10; i++) {
    await other.cloud.sync();
    seen.add(Object.keys(await other.view()).length);
  }
  assert.deepEqual([...seen].sort(), [0, 1300]);
  await phone.share(g, 'private');
  await phone.sync();
  for (let i = 0; i < 4; i++) await other.cloud.sync();
  assert.deepEqual([...seen].sort(), [0, 1300]);
  assert.equal(Object.keys(await other.view()).length, 0);
  w.end();
});

test('家族は直せるが、共有は切り替えられない。他人の名前でまとまりを作れない', async () => {
  const { w, one, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'mine');
  await settle(phone, other);
  await other.put(g, 'x', 'fixed');
  await other.put(g, 'y', 'added');
  await settle(other, phone);
  assert.deepEqual(await phone.view(), { [`${g}/x`]: 'fixed', [`${g}/y`]: 'added' });
  await assert.rejects(other.share(g, 'private'), code('forbidden'));
  const base = { at: w.now, base: Number.MAX_SAFE_INTEGER };
  const { body } = w.call('/v1/sync', keyOf(other), {
    token: null, now: w.now, ops: [
      { ...base, uid: 'a', kind: 'share', group: g, scope: 'private' },
      { ...base, uid: 'b', kind: 'group', group: `${one}.${'1'.repeat(32)}`, service: 'notes', scope: 'family' },
    ],
  });
  assert.deepEqual((body as { results: { status: string }[] }).results.map((r) => r.status), ['forbidden', 'not_found']);
  await phone.sync();
  assert.equal((await phone.cloud.groups('notes'))[0]!.scope, 'family');
  w.end();
});

// ---- 書いている間に共有が切り替わっていた場合 ----

test('例1：「自分だけ」のつもりで書いた分は、家族になっていたら手元に残り、確認して送り直すまで誰にも届かない', async () => {
  const { w, two, phone, mac, other } = await family();
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'plain');
  await settle(phone, mac, other);
  await phone.put(g, 'x', 'SECRET-1');
  await phone.put(g, 'new', 'SECRET-2');
  const elsewhere = await phone.create('things', 'private');
  await phone.put(elsewhere, 't', 'unrelated');
  await mac.share(g, 'family');
  await mac.sync();
  await settle(phone, mac, other);

  assert.deepEqual(await other.view(), { [`${g}/x`]: 'plain' });
  assert.equal((await mac.view())[`${elsewhere}/t`], 'unrelated'); // 関係のない変更は止まらない
  await settle(phone, other); // 黙って送り直したりしない
  await phone.reopen();
  w.now += 400 * 24 * 3600_000;
  await phone.sync();
  const held = await phone.cloud.held('notes');
  assert.deepEqual(held.map((h) => [h.id, h.data, h.scope, h.reason]).sort(), [
    ['new', 'SECRET-2', 'private', 'scope_changed'], ['x', 'SECRET-1', 'private', 'scope_changed'],
  ]);
  assertNever(w, two, ['SECRET']);

  const x = held.find((h) => h.id === 'x')!;
  await assert.rejects(phone.cloud.resendHeld(x.k, 'private'), code('scope')); // 確認した共有の状態が違う
  assert.equal((await phone.cloud.held()).length, 2);
  await phone.cloud.resendHeld(x.k, 'family');
  await settle(phone, other);
  assert.deepEqual(await other.view(), { [`${g}/x`]: 'SECRET-1' });
  await phone.cloud.discardHeld(held.find((h) => h.id === 'new')!.k);
  assert.deepEqual(await phone.cloud.held(), []);
  assertNever(w, two, ['SECRET-2']);
  w.end();
});

test('例2：家族が書いている間に「自分だけ」に戻っていたら、自分が書いた分だけが手元に残り、新しい件として入れ直せる', async () => {
  const { w, one, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'owner wrote');
  await phone.put(g, 'y', 'owner wrote too');
  await settle(phone, other);
  await other.put(g, 'x', 'other wrote');
  await phone.share(g, 'private');
  await settle(phone, other);
  assert.deepEqual(await other.view(), {});
  await other.reopen();
  const [h, ...rest] = await other.cloud.held();
  assert.deepEqual([h!.data, h!.reason, rest.length], ['other wrote', 'not_found', 0]);
  assert.ok(!JSON.stringify(await other.store.tx('readonly', async (tx) => [await tx.all('items'), await tx.all('held')])).includes('owner wrote'));
  await assert.rejects(other.cloud.resendHeld(h!.k, 'family'), code('not_found'));
  const fresh = await other.cloud.saveHeldAsNew(h!.k);
  await settle(other, phone);
  assert.deepEqual(await other.view(), { [`${fresh}/x`]: 'other wrote' });
  assert.deepEqual(await other.cloud.held(), []);
  assert.deepEqual(await phone.view(), { [`${g}/x`]: 'owner wrote', [`${g}/y`]: 'owner wrote too' });
  assertNever(w, one, ['other wrote']);
  w.end();
});

test('逆向き：「家族」のつもりで書いた持ち主の分は、「自分だけ」になっていてもそのまま入る', async () => {
  const { w, two, phone, mac, other } = await family();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'shared');
  await settle(phone, mac, other);
  await phone.put(g, 'x', 'LATER');
  await mac.share(g, 'private');
  await settle(mac, phone, mac, other);
  for (const d of [phone, mac]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'LATER' });
  assert.deepEqual(await phone.cloud.held(), []);
  assertNever(w, two, ['LATER']);
  w.end();
});

test('切り替えと送信がほぼ同時でも、どちらが先に届いても漏れない', async () => {
  for (const shareFirst of [true, false]) for (const sentTwice of [true, false]) {
    const { w, two, phone, mac, other } = await family();
    const g = await phone.create('notes', 'private');
    await phone.put(g, 'x', 'plain');
    await settle(phone, mac, other);
    await mac.share(g, 'family');
    await phone.put(g, 'x', 'SECRET');
    if (!shareFirst) {
      if (sentTwice) { // 届いたが返事がない。切り替えのあとにもう一度送る
        phone.fault = () => 'drop_reply';
        await phone.cloud.sync();
        phone.fault = () => 'none';
      } else await phone.sync();
    }
    await mac.sync();
    if (shareFirst && sentTwice) {
      phone.fault = () => 'drop_reply';
      await phone.cloud.sync();
      phone.fault = () => 'none';
    }
    await settle(phone, mac, other);
    if (shareFirst) {
      // 切り替えたあとに届いたものは入らない。返事が切れても、断られたことは伝わる
      assertNever(w, two, ['SECRET']);
      assert.deepEqual((await phone.cloud.held()).map((h) => h.data), ['SECRET']);
      assert.deepEqual(await other.view(), { [`${g}/x`]: 'plain' });
    } else {
      // 先に入っていたものは、持ち主が共有した中身の一部
      assert.deepEqual(await phone.cloud.held(), []);
      assert.deepEqual(await other.view(), { [`${g}/x`]: 'SECRET' });
    }

    // 家族の書き込みと「自分だけ」への切り替え
    await other.put(g, 'x', 'by other');
    await mac.share(g, 'private');
    const order = shareFirst ? [mac, other] : [other, mac];
    if (sentTwice) {
      other.fault = () => 'drop_reply';
      await order[0]!.cloud.sync();
      await order[1]!.cloud.sync();
      other.fault = () => 'none';
    }
    await settle(...order, phone);
    assert.deepEqual(await other.view(), {});
    assert.equal((await other.cloud.held()).length, shareFirst ? 1 : 0);
    assert.equal((await phone.view())[`${g}/x`] === 'by other', !shareFirst);
    w.end();
  }
});

test('「自分だけ」の間に負けた版が、家族が消したときに代わりに出てこない', async () => {
  const { w, two, phone, mac, other } = await family();
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'first');
  await settle(phone, mac);
  await mac.put(g, 'x', 'SECRET'); // オフラインで書き、あとで負ける
  await phone.put(g, 'x', 'shown');
  await phone.share(g, 'family');
  await settle(phone, other);
  await phone.share(g, 'private');
  await phone.sync();
  await mac.sync();
  assert.ok((await mac.cloud.history(g, 'x')).versions.some((v) => v.data === 'SECRET' && v.lost));
  await phone.share(g, 'family');
  await phone.sync();
  await other.remove(g, 'x'); // 前に見た版を消しただけで、この間のことは知らない
  await settle(other, phone, mac);
  assert.deepEqual(await other.view(), {});
  assertNever(w, two, ['SECRET']);
  w.end();
});

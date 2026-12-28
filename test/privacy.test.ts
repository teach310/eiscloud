import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { test } from 'node:test';
import type { CloudError } from '../src/client/index.ts';
import { LIMITS, type Op } from '../src/shared/protocol.ts';
import { Device, MIN, World, random, testing } from './harness.ts';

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
  // ファイルの ID、大きさ、ハッシュも、手がかりになる
  const file = await phone.cloud.addFile(g, new Blob(['x'.repeat(987)]));
  await phone.cloud.write((x) => x.put(g, 'item-file', 'SECRET4', [file]));
  await phone.cloud.sendFiles();
  await phone.sync();
  const { hash } = w.app.db.get<{ hash: string }>('SELECT hash FROM files WHERE done = 1')!;
  await other.sync();
  const ghost = `${one}.${'0'.repeat(32)}`;
  // ID を知っていて問い合わせても、存在しない場合とまったく同じ返事になる
  const ask = async (group: string, id: string) => {
    const from = w.replies.length;
    const base = { group, id, at: w.now, base: 0, baseVer: null };
    await other.cloud.history(group, id);
    w.call('/v1/sync', keyOf(other), {
      token: null, tab: null, now: w.now, ops: [
        { ...base, uid: 'u1', kind: 'put', data: 1, scope: 'family' }, { ...base, uid: 'u2', kind: 'delete' },
        { ...base, uid: 'u3', kind: 'share', scope: 'family', seen: null, shown: [], cancels: [] }, { ...base, uid: 'u4', kind: 'group', service: 'diary' },
        { ...base, uid: 'u5', kind: 'put', data: 1, scope: 'private' },
      ].map((o) => ({ ...o, uid: o.uid + (group === g ? 'a' : 'b') })),
    });
    return w.replies.slice(from).map((r) => r.text.replace(/"token":"[^"]*"/, '').replace(/"uid":"(u\d)[ab]"/g, '$1'));
  };
  assert.deepEqual(await ask(g, 'item-second'), await ask(ghost, 'item-second'));
  await other.cloud.trash();
  assertNever(w, two, ['SECRET', 'item-', 'diary', g, file, hash, '"size":987']);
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
  const base = { at: w.now, base: Number.MAX_SAFE_INTEGER, seen: null, shown: [], cancels: [] };
  const { body } = w.call('/v1/sync', keyOf(other), {
    token: null, tab: null, now: w.now, ops: [
      { ...base, uid: 'a', kind: 'share', group: g, scope: 'private' },
      { ...base, uid: 'b', kind: 'group', group: `${one}.${'1'.repeat(32)}`, service: 'notes' },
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
      // 共有を押した画面に、先に入っていたものはまだ出ていなかった。共有を取りやめ、見てから押し直してもらう
      assert.deepEqual(await phone.cloud.held(), []);
      assertNever(w, two, ['SECRET']);
      assert.deepEqual([await other.view(), await mac.cloud.blockedShares()], [{}, [g]]);
      await mac.share(g, 'family');
      await settle(mac, other, phone);
      assert.deepEqual([await other.view(), await mac.cloud.blockedShares()], [{ [`${g}/x`]: 'SECRET' }, []]);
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

// ---- 「家族にする」が届くまでの間 ----

test('共有が届く前に消した行と、書き直す前の中身は、家族の画面、履歴、ゴミ箱のどこにも出ない', async () => {
  for (const mergeMs of [0, MIN]) for (const order of ['直す→共有→直す', '共有→直す', '共有→戻す→直す→共有', '家族で作る→直す', '送れなかった共有→直す', '送れなかった共有→戻す→直す→共有']) {
    const { w, one, two, other } = await family();
    const phone = await w.device(one, { mergeMs });
    const g = await phone.create('notes', order.startsWith('家族') ? 'family' : 'private');
    await phone.put(g, 'line', 'SECRET-LINE');
    await phone.put(g, 'memo', 'SECRET-MEMO');
    if (!order.startsWith('家族')) await settle(phone, other);
    w.now += 10 * MIN;
    const tried = async () => {
      phone.fault = () => 'drop_request';
      await phone.cloud.sync();
      phone.fault = () => 'none';
    };
    const clean = async () => {
      await phone.remove(g, 'line');
      await phone.put(g, 'memo', 'clean');
    };
    if (order.startsWith('直す')) await clean();
    if (!order.startsWith('家族')) await phone.share(g, 'family');
    if (order.startsWith('送れなかった')) await tried();
    if (order.includes('戻す')) {
      await phone.share(g, 'private');
      await phone.sync();
      await other.sync();
      assert.deepEqual(await other.groups(), [], order);
    }
    await clean();
    if (order.includes('戻す')) await phone.share(g, 'family');
    await settle(phone, other);
    assert.deepEqual(await other.view(), { [`${g}/memo`]: 'clean' }, order);
    await other.cloud.history(g, 'memo');
    await other.cloud.history(g, 'line');
    await other.cloud.trash();
    assertNever(w, two, ['SECRET']);
    assert.deepEqual(await phone.view(), { [`${g}/memo`]: 'clean' }, order);
    w.end();
  }
});

test('共有を押してからたくさん消し、送信が途中で切れても、消した行は家族に見えない', async () => {
  const { w, two, phone, other } = await family();
  const g = await phone.create('notes', 'private');
  await phone.cloud.write((x) => { for (let i = 0; i < 250; i++) x.put(g, `i${i}`, `SECRET${i}`); });
  await settle(phone, other);
  await phone.share(g, 'family');
  await phone.cloud.write((x) => { for (let i = 0; i < 250; i++) x.remove(g, `i${i}`); });
  let calls = 0;
  phone.fault = () => (++calls > 1 ? 'drop_request' : 'none');
  await phone.cloud.sync();
  await other.sync();
  phone.fault = () => 'none';
  await settle(phone, other);
  assert.deepEqual([await other.view(), await other.groups()], [{}, [g]]);
  await other.cloud.trash();
  assertNever(w, two, ['SECRET']);
  w.end();
});

test('届いたが返事がなかった共有を取り消すと、「自分だけ」に戻る。取り消した共有があとから届いても、家族にならない', async () => {
  const { w, two, phone, other } = await family();
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'shown');
  await settle(phone, other);
  await phone.share(g, 'family');
  const late = (await phone.store.tx('readonly', (tx) => tx.all('outbox'))).map((p) => p.op);
  phone.fault = () => 'drop_reply';
  await phone.cloud.sync();
  phone.fault = () => 'none';
  await phone.share(g, 'private');
  await phone.put(g, 'x', 'SECRET');
  await settle(phone, other);
  assert.deepEqual([await other.groups(), await phone.cloud.held()], [[], []]);

  // 届く前に取り消した場合。通信の途中に残っていた前の送信が、あとから届く
  await phone.share(g, 'family');
  const [op] = (await phone.store.tx('readonly', (tx) => tx.all('outbox'))).map((p) => p.op);
  phone.fault = () => 'drop_request';
  await phone.cloud.sync();
  phone.fault = () => 'none';
  await phone.share(g, 'private');
  await phone.sync();
  w.call('/v1/sync', phone.key, { token: null, tab: null, now: w.now, ops: [op, ...late] });
  await settle(phone, other);
  assert.deepEqual(await other.groups(), []);
  assertNever(w, two, ['SECRET']);
  w.end();
});

test('共有を押したとき画面になかった、別の端末の書き込みがあれば、共有を取りやめて本人に見せる', async () => {
  const { w, two, phone, mac, other } = await family();
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'plain');
  await settle(phone, mac, other);
  await mac.put(g, 'x', 'SECRET-1');
  await mac.put(g, 'y', 'SECRET-2');
  await mac.sync(); // phone の画面にはまだ出ていない
  await phone.share(g, 'family');
  await phone.put(g, 'z', 'after');
  await settle(phone, other, mac);
  assertNever(w, two, ['SECRET']);
  assert.deepEqual([await phone.cloud.blockedShares('notes'), await phone.cloud.held()], [[g], []]);
  assert.equal((await phone.cloud.groups('notes'))[0]!.scope, 'private');
  assert.equal(Object.keys(await phone.view()).length, 3);
  await phone.reopen();
  assert.deepEqual(await phone.cloud.blockedShares(), [g]);
  await phone.remove(g, 'y');
  await phone.share(g, 'family');
  assert.deepEqual(await phone.cloud.blockedShares(), []);
  await settle(phone, other);
  assert.deepEqual(await other.view(), { [`${g}/x`]: 'SECRET-1', [`${g}/z`]: 'after' });
  await other.cloud.trash();
  assertNever(w, two, ['SECRET-2']);
  w.end();
});

/** 自分だけのまとまりを、自分の3台が持っているところから始める */
async function mine() {
  const w = new World();
  const one = w.person('one');
  const [phone, mac, pc] = [await w.device(one), await w.device(one), await w.device(one)];
  const other = await w.device(w.person('two'));
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'old');
  for (const d of [phone, mac, pc, other]) await d.sync();
  return { w, phone, mac, pc, other, g };
}

test('共有を取り消す前に書いた分も「自分だけ」のつもりとして扱い、別の端末が家族にしていたら手元に残す', async () => {
  const { w, phone, mac, other, g } = await mine();
  await phone.share(g, 'family');
  await phone.put(g, 'x', 'SECRET');
  await phone.share(g, 'private');
  await mac.share(g, 'family');
  for (const d of [mac, phone, other]) await d.sync();
  assert.deepEqual(await other.view(), { [`${g}/x`]: 'old' });
  assert.deepEqual((await phone.cloud.held()).map((h) => [h.data, h.reason]), [['SECRET', 'scope_changed']]);
  w.end();
});

test('「家族」のつもりで書いても、「自分だけ」に入った分は、見ていない端末から共有しても家族に届かない', async () => {
  const { w, phone, mac, other, g } = await mine();
  await phone.share(g, 'family');
  for (const d of [phone, mac]) await d.sync();
  await phone.put(g, 'x', 'SECRET');
  await mac.share(g, 'private');
  await mac.sync();
  await phone.sync();
  await mac.share(g, 'family');
  for (const d of [mac, other]) await d.sync();
  assert.deepEqual(await other.view(), {});
  assert.deepEqual(await mac.cloud.blockedShares(), [g]);
  w.end();
});

test('変更を何ページにも分けて受け取る途中で共有を押しても、まだ届いていない中身は家族に見えない', async () => {
  const { w, phone, mac, pc, other, g } = await mine();
  await pc.put(g, 'x', 'older edit');
  await phone.put(g, 'x', 'SECRET');
  await phone.sync();
  const many = await phone.create('things', 'private');
  await phone.cloud.write((t) => {
    for (let i = 0; i < LIMITS.pageRows; i++) t.put(many, `i${i}`, i);
  });
  await phone.sync();
  await pc.sync(); // x の番号だけが後ろへ動き、mac には最後のページで届く
  let calls = 0;
  mac.fault = () => (++calls > 1 ? 'drop_request' : 'none');
  assert.equal(await mac.cloud.sync(), 'offline');
  assert.equal((await mac.view())[`${g}/x`], 'old');
  await mac.share(g, 'family');
  mac.fault = () => 'none';
  for (const d of [mac, other]) await d.sync();
  assert.deepEqual(await other.view(), {});
  assert.deepEqual(await mac.cloud.blockedShares(), [g]);
  w.end();
});

test('「送れなかった分」を2つ続けて送り直しても、まとめられず、先の1つも履歴に残る', async () => {
  const w = new World();
  const one = w.person('one');
  const phone = await w.device(one);
  const mac = await w.device(one, { mergeMs: MIN });
  const g = await phone.create('notes', 'private');
  await phone.put(g, 'x', 'old');
  for (const d of [phone, mac]) await d.sync();
  await phone.share(g, 'family');
  await phone.sync();
  await mac.put(g, 'x', 'first');
  w.now += 2 * MIN;
  await mac.put(g, 'x', 'second');
  await mac.sync();
  const held = (await mac.cloud.held()).sort((a, b) => a.wroteAt - b.wroteAt);
  assert.deepEqual(held.map((h) => h.data), ['first', 'second']);
  for (const h of held) await mac.cloud.resendHeld(h.k, 'family');
  await mac.put(g, 'x', 'third');
  await mac.sync();
  assert.deepEqual((await mac.cloud.history(g, 'x')).versions.map((v) => v.data), ['second', 'first', 'old']);
  w.end();
});

test('負けて履歴に入った自分の書き込みが、別の端末の削除で生き返っても、見ないまま共有しない', async () => {
  const { w, phone, mac, pc, other, g } = await mine();
  await phone.put(g, 'x', 'SECRET');
  await mac.put(g, 'x', 'newer');
  for (const d of [mac, pc, phone]) await d.sync();
  await phone.sync();
  assert.equal((await phone.view())[`${g}/x`], 'newer');
  await pc.remove(g, 'x');
  await pc.sync(); // pc が見ていない SECRET が代わりに残る
  await phone.share(g, 'family');
  for (const d of [phone, other]) await d.sync();
  assert.deepEqual(await other.view(), {});
  assert.deepEqual(await phone.cloud.blockedShares(), [g]);
  assert.equal((await phone.view())[`${g}/x`], 'SECRET');
  w.end();
});

test('返事が届かなかった自分の書き込みが生き返ったあと、知らずに消して、同じ送信で共有しても（押してから消しても）、家族に見えない', async () => {
  for (const pressFirst of [false, true]) {
    const { w, phone, mac, other, g } = await mine();
    await phone.put(g, 'x', 'SECRET');
    w.now += MIN;
    await mac.put(g, 'x', 'newer');
    await mac.sync();
    phone.fault = () => 'drop_reply';
    await phone.cloud.sync(); // SECRET は負けて履歴に入ったが、phone は届いたことを知らない
    phone.fault = () => 'none';
    await mac.remove(g, 'x');
    await mac.sync(); // mac が見ていない SECRET が代わりに残る
    if (pressFirst) await phone.share(g, 'family'); // 押したときは SECRET が見えているが、届く前に消す
    await phone.remove(g, 'x');
    if (!pressFirst) await phone.share(g, 'family');
    assert.deepEqual(await phone.view(), {}); // 押した画面には何もない。送るのは、書き込み、削除、共有の3つ
    for (const d of [phone, other]) await d.sync();
    assert.deepEqual(await other.view(), {});
    assert.deepEqual(await phone.cloud.blockedShares(), [g]);
    assert.equal((await phone.view())[`${g}/x`], 'SECRET');
    w.end();
  }
});

test('共有を押したあと、送り終える前に別の端末の書き込みが届いて画面に出ても、押したときに見ていないので共有しない', async () => {
  const { w, phone, mac, other, g } = await mine();
  await phone.cloud.write((t) => { for (let i = 0; i < LIMITS.opsPerRequest; i++) t.put(g, `i${i}`, i); });
  await phone.share(g, 'family'); // 変更が多いので、共有は2回目の送信になる
  await mac.put(g, 'x', 'SECRET');
  await mac.sync(); // phone には、1回目の返事で届く
  let calls = 0;
  phone.fault = () => (++calls > 1 ? 'drop_request' : 'none');
  assert.equal(await phone.cloud.sync(), 'offline');
  phone.fault = () => 'none';
  assert.equal((await phone.view())[`${g}/x`], 'SECRET');
  await phone.put(g, 'y', 'after'); // 押したあとに書いても、届いた版は「見て押した」ことにならない
  await phone.sync();
  assert.deepEqual(await phone.cloud.blockedShares(), [g]);
  await other.sync();
  assert.deepEqual(await other.view(), {});
  await phone.share(g, 'family'); // 見て押し直せば、共有される
  for (const d of [phone, other]) await d.sync();
  assert.equal((await other.view())[`${g}/x`], 'SECRET');
  w.end();
});

test('もう家族に見えていた中身は、押した画面にまだ届いていなくても、共有を断る理由にしない', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'mine');
  await settle(phone, other);
  await other.put(g, 'y', 'theirs');
  await other.sync();
  phone.fault = () => 'drop_reply';
  await phone.share(g, 'private');
  await phone.cloud.sync();
  phone.fault = () => 'none';
  await phone.share(g, 'family');
  assert.deepEqual(await phone.view(), { [`${g}/x`]: 'mine' }); // y を見ないまま押した
  await settle(phone, other);
  assert.deepEqual(await phone.cloud.blockedShares(), []);
  for (const d of [phone, other]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'mine', [`${g}/y`]: 'theirs' });
  w.end();
});

test('1回の書き込みの中で共有を押して取り消すと、何もなかったことになる', async () => {
  const { w, phone, other, g } = await mine();
  await phone.cloud.write((t) => {
    t.share(g, 'family');
    t.put(g, 'x', 'SECRET');
    t.share(g, 'private');
  });
  await settle(phone, other);
  assert.deepEqual(await other.view(), {});
  assert.equal((await phone.view())[`${g}/x`], 'SECRET');
  assert.deepEqual(await phone.cloud.blockedShares(), []);
  w.end();
});

// TypeScript 版の上限を小さくして試す。Rust 版は、本物の上限で試す（test/rust.test.ts）
test('件が多すぎて版の一覧に入らないまとまりは、はっきり断る。押したあとに増えても、漏れず、同期も止まらない', { skip: testing.client !== 'ts' }, async (t) => {
  // 上限いっぱいでも、1回の送信に入る（ver は 32 文字）
  assert.ok(LIMITS.shown * '"",'.length + LIMITS.shown * 32 < LIMITS.sendBytes);
  const limits: { shown: number } = LIMITS;
  const { shown } = limits;
  t.after(() => { limits.shown = shown; });
  limits.shown = 3;
  const { w, phone, other } = await mine();
  const g = await phone.create('notes', 'private');
  for (const id of ['a', 'b', 'c']) await phone.put(g, id, id);
  await phone.share(g, 'family'); // ちょうど上限
  await phone.put(g, 'd', 'd'); // 押したあとに超えた
  phone.onArrive = async (_, body) => {
    for (const op of (body as { ops?: Op[] }).ops ?? []) if (op.kind === 'share') assert.ok(op.shown.length <= 3);
    return () => undefined;
  };
  for (const d of [phone, other]) await d.sync();
  assert.equal(await phone.cloud.pendingCount(), 0);
  assert.deepEqual(await phone.cloud.blockedShares(), [g]);
  assert.ok(!(await other.groups()).includes(g));
  await assert.rejects(phone.share(g, 'family'), code('too_large'));
  assert.deepEqual(await phone.cloud.blockedShares(), [g]);
  assert.equal(Object.keys(await phone.view('notes')).filter((k) => k.startsWith(g)).length, 4);
  await phone.remove(g, 'd');
  await phone.share(g, 'family');
  for (const d of [phone, other]) await d.sync();
  assert.deepEqual(Object.keys(await other.view()).sort(), ['a', 'b', 'c'].map((id) => `${g}/${id}`));
  w.end();
});

test('負けた自分の版が生き返ったことを知らずに消しても、生き返った版は残る', async () => {
  const { w, phone, mac, pc, g } = await mine();
  await phone.put(g, 'x', 'A1');
  await mac.put(g, 'x', 'B1');
  for (const d of [mac, phone]) await d.sync();
  assert.equal((await phone.view())[`${g}/x`], 'B1');
  await mac.remove(g, 'x');
  await phone.remove(g, 'x');
  for (const d of [mac, phone, mac]) await d.sync();
  for (const d of [phone, mac]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'A1' });
  // A1 を見ていない pc が、上から書いて、それを消した。A1 はまた残る
  await pc.put(g, 'x', 'C1');
  await pc.remove(g, 'x');
  for (const d of [pc, phone]) await d.sync();
  for (const d of [phone, pc]) assert.deepEqual(await d.view(), { [`${g}/x`]: 'A1' });
  w.end();
});

test('取りやめた共有のお知らせは、別の端末で共有されたら消え、また「自分だけ」に戻しても出ない', async () => {
  const { w, phone, mac, g } = await mine();
  await mac.put(g, 'n', 'unseen');
  await mac.sync();
  await phone.share(g, 'family');
  await phone.sync();
  assert.deepEqual(await phone.cloud.blockedShares(), [g]);
  await mac.share(g, 'family');
  for (const d of [mac, phone]) await d.sync();
  assert.deepEqual(await phone.cloud.blockedShares(), []);
  await mac.share(g, 'private');
  for (const d of [mac, phone]) await d.sync();
  assert.deepEqual(await phone.cloud.blockedShares(), []);
  w.end();
});

test('「自分だけ」の間に消した件の印は、その件を消そうとした家族への返事に入らない', async () => {
  const { w, phone, other, g } = await mine();
  await phone.share(g, 'family');
  for (const d of [phone, other]) await d.sync();
  await phone.share(g, 'private');
  await phone.put(g, 'x', 'SECRET');
  await phone.remove(g, 'x');
  await phone.share(g, 'family');
  await phone.sync();
  await other.remove(g, 'x');
  const since = w.replies.length;
  await other.sync();
  assertNever(w, other.person, ['"deleted"', '"x"'], since);
  assert.deepEqual(await other.view(), {});
  w.end();
});

/**
 * 家族に見えないものだけが違う2つの世界で、家族が同じことを尋ねたときの、返事の全部。
 * size は、見えないものの大きさ。null なら、そこには何もなく、同じ数の変更が、家族の知らないまとまりに入っている。
 * 全部で 1GB ほどになるので、ハッシュと、はじめのところだけを返す
 */
async function repliesWith(size: number | null, recover = false): Promise<{ hash: string; start: string }[]> {
  const w = new World(random(7));
  const [one, two] = [w.person('one'), w.person('two')];
  const [phone, mac, other] = [await w.device(one), await w.device(one), await w.device(two)];
  const secret = 'x'.repeat(size ?? 10);
  const [unseen, shared, elsewhere] = [await phone.create('notes', 'family'), await phone.create('notes', 'family'), await phone.create('notes', 'private')];
  for (const g of [unseen, shared]) for (const id of ['a', 'b', 'c']) await phone.put(g, id, 'known');
  await settle(phone, mac, other);
  const old = (await other.store.tx('readonly', (tx) => tx.itemsOf(shared))).find((i) => i.id === 'c')!;
  await phone.remove(shared, 'c');
  await settle(phone, mac, other);
  for (const g of [unseen, shared]) await phone.share(g, 'private');
  await settle(phone, mac, other);

  /** 見えないものを置く場所。なければ、家族の知らないまとまりに置く */
  const at = (g: string) => (size === null ? elsewhere : g);
  if (size === null) for (const id of ['a', 'b', 'c']) await phone.put(elsewhere, id, 'known');
  else for (const id of ['a', 'b', 'c']) await phone.put(elsewhere, `${id}2`, 'known');
  await settle(phone, mac);
  // もう見えないまとまり：書き直した件、消した件、新しい件、ファイル
  await phone.put(at(unseen), 'a', secret);
  await phone.remove(at(unseen), 'b');
  await phone.put(at(unseen), 'new', secret);
  const file = await phone.cloud.addFile(at(unseen), new Blob([secret.slice(0, 500)]));
  await phone.cloud.write((x) => x.put(at(unseen), 'file', secret, [file]));
  await phone.sync();
  await phone.cloud.sendFiles();
  // また見せるまとまり：「自分だけ」の間の前の版、同時に直して負けた版、消した件
  await phone.put(at(shared), 'hidden', secret);
  await phone.put(at(shared), 'hidden2', secret);
  await settle(phone, mac);
  mac.offline = true;
  await mac.put(at(shared), 'hidden2', `${secret}lost`);
  await phone.put(at(shared), 'hidden2', 'now');
  await phone.sync();
  mac.offline = false;
  await settle(mac, phone);
  // 「家族」の間に消した件を、作り直して消す
  await phone.put(at(shared), 'c', secret);
  await phone.sync();
  for (const id of ['hidden', 'hidden2', 'c']) await phone.remove(at(shared), id);
  await settle(phone, mac);
  await phone.share(shared, 'family');
  await settle(phone, mac);

  const from = w.replies.length;
  let n = 0;
  const base = () => ({ uid: `probe${n++}`, at: w.now, base: 0, baseVer: null });
  const ask = (path: string, body: object) => w.call(path, other.key, body);
  const sync = (...ops: object[]) => ask('/v1/sync', { token: null, tab: null, now: w.now, ops });
  const mine = `${two}.${'0'.repeat(32)}`;
  sync({ ...base(), kind: 'group', group: mine, service: 'notes' });
  // 詰め物の量を変えながら、最後の1つが返事に入るかを見る。
  // recover では詰めない。そのあとで何度も控えに戻すとき、大きなデータベースを丸ごと写すことになり、時間のほとんどがそれになる
  for (const [group, id] of [[unseen, 'a'], [unseen, 'b'], [unseen, 'new'], [unseen, 'file'], [shared, 'hidden'], [shared, 'hidden2'], [shared, 'c'], [shared, 'a']] as const) {
    for (const pad of recover ? [LIMITS.pageBytes] : [1, 300, 5_000, 60_000, 150_000]) {
      let left = LIMITS.pageBytes - pad;
      const fill: object[] = [];
      for (; left > 0; left -= 200_000) fill.push({ ...base(), kind: 'put', group: mine, id: `fill${fill.length}`, scope: 'private', data: 'x'.repeat(Math.min(left, 200_000) - 2) });
      sync(...fill, { ...base(), kind: 'delete', group, id });
    }
    ask('/v1/history', { group, id, before: null });
    ask('/v1/files/begin', { group, id: file, size: secret.length, hash: null, lost: null, ask: true });
  }
  ask('/v1/trash', { before: null });
  // 控えから戻したサーバーに、失われた時点の印を持つ家族が、好きな時刻と番号で送り直す
  const saved = w.backup();
  await phone.put(elsewhere, 'later', 1);
  await phone.sync();
  await other.sync();
  const token = (await other.store.tx('readonly', (tx) => tx.get('meta', 'token')))!.v;
  if (recover) for (const rev of [1, old.rev, w.app.db.get<{ n: number }>('SELECT max(seq) AS n FROM items')!.n, Number(String(token).split(':')[2]), 9e15]) for (const born of new Set([1, rev])) for (const ver of [old.ver, 'made-up']) for (const stamp of [1, w.now]) {
    for (const deleted of [false, true]) for (const group of [unseen, shared]) {
      w.restore(saved);
      const items = ['a', 'b', 'c', 'new', 'hidden', 'hidden2', 'nothing'].map((id) => ({
        group, id, deleted, data: deleted ? null : 1, ver: ver === old.ver ? ver : `${ver}-${id}`, was: deleted ? old.ver : null, stamp, rev, born, scope: 'family',
      }));
      const { status } = ask('/v1/recover', { token, tab: null, groups: [], items });
      assert.equal(status, 200);
      sync();
      for (const id of ['c', 'hidden', 'nothing']) {
        ask('/v1/history', { group, id, before: null });
        sync({ ...base(), at: 1, kind: 'put', group, id, scope: 'family', data: 2 }, { ...base(), kind: 'delete', group, id });
      }
      ask('/v1/trash', { before: null });
    }
  }
  w.restore(saved);
  // 消したことが見えない件に、古い時刻で書く
  for (const id of ['hidden', 'hidden2', 'c', 'nothing']) sync({ ...base(), at: 1, kind: 'put', group: shared, id, scope: 'family', data: 1 });
  await other.sync();
  const out = w.replies.slice(from).filter((r) => r.person === two).map((r) => ({
    hash: createHash('sha256').update(r.path).update(' ').update(r.text).digest('hex'),
    start: Buffer.from(`${r.path} ${r.text.slice(0, 300)}`).toString(), // 写して、元の長い文字を残さない
  }));
  w.end();
  return out;
}
test('家族に見えない件があるか、どれだけ大きいかで、家族への返事は1バイトも変わらない', async () => {
  for (const [recover, sizes] of [[false, [1, 4_000, 200_000]], [true, [1]]] as const) {
    const none = await repliesWith(null, recover);
    assert.ok(none.length > 50);
    for (const size of sizes) {
      const got = await repliesWith(size, recover);
      assert.equal(got.length, none.length);
      got.forEach(({ hash, start }, i) => assert.ok(hash === none[i]!.hash, `大きさ ${size}：${i} 番目の返事が違う\n${start}\n${none[i]!.start}`));
    }
  }
});

test('「家族」の間に消した件は、「自分だけ」の間に作り直して消しても、家族のゴミ箱に残る', async () => {
  const { w, phone, other } = await family();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'a', 'shown');
  await phone.sync();
  await phone.remove(g, 'a');
  await settle(phone, other);
  const before = await other.cloud.trash();
  assert.equal(before.items[0]!.data, 'shown');
  await phone.share(g, 'private');
  await phone.put(g, 'a', 'secret');
  await phone.sync();
  await phone.remove(g, 'a');
  await phone.sync();
  await phone.share(g, 'family');
  await settle(phone, other);
  assert.deepEqual(await other.cloud.trash(), before);
  assert.deepEqual((await phone.cloud.trash()).items.map((i) => i.data), ['secret']);
  w.end();
});

test('控えのあとに「自分だけ」で作り直して消した件を、持ち主が送り直しても、家族への返事は1バイトも変わらない', async () => {
  const replies = async (secret: boolean): Promise<string[]> => {
    const w = new World(random(9));
    const [one, two] = [w.person('one'), w.person('two')];
    const [phone, other] = [await w.device(one), await w.device(two)];
    const [g, elsewhere] = [await phone.create('notes', 'family'), await phone.create('notes', 'private')];
    for (const x of [g, elsewhere]) await phone.put(x, 'c', 'known');
    await settle(phone, other);
    for (const x of [g, elsewhere]) await phone.remove(x, 'c');
    await settle(phone, other);
    const saved = w.backup();
    other.offline = true;
    await phone.share(g, 'private');
    await phone.sync();
    const at = secret ? g : elsewhere;
    await phone.put(at, 'c', 'SECRET');
    await phone.sync();
    await phone.remove(at, 'c');
    await phone.sync();
    w.restore(saved);
    const from = w.replies.length;
    // 持ち主の印だけが先に戻り、共有の切り替えは、まだ戻っていない時点
    const token = (await phone.store.tx('readonly', (tx) => tx.get('meta', 'token')))!.v;
    const mark = (await phone.store.tx('readonly', (tx) => tx.itemsOf(at))).find((i) => i.id === 'c')!;
    assert.equal(mark.deleted, true);
    const { k: _, mark: _m, seq: _s, ...item } = mark as typeof mark & { k: string; mark: number };
    w.call('/v1/recover', phone.key, { token, tab: null, groups: [], items: [{ ...item, scope: 'private' }] });
    let n = 0;
    const sync = (...ops: object[]) =>
      w.call('/v1/sync', other.key, { token: null, tab: null, now: w.now, ops: ops.map((o) => ({ uid: `probe${n++}`, at: 1, base: 0, baseVer: null, group: g, id: 'c', ...o })) });
    sync();
    sync({ kind: 'delete' });
    w.call('/v1/history', other.key, { group: g, id: 'c', before: null });
    w.call('/v1/trash', other.key, { before: null });
    sync({ kind: 'put', scope: 'family', data: 1 });
    sync();
    const out = w.replies.slice(from).filter((r) => r.person === two).map((r) => r.text);
    w.end();
    return out;
  };
  const [none, some] = [await replies(false), await replies(true)];
  assert.ok(none.length === 6 && none[1]!.includes('"deleted":true'));
  assert.deepEqual(some, none);
});

test('控えのあとの「自分だけ」の間に、書き直してから消したことは、家族への返事から分からない', async () => {
  // 送り直しの順によっては、消した件が戻る。そのとき家族に見えるのは、「持ち主が何も隠さず、消してもいない」場合と同じ姿になる
  type What = '消さない' | '消す' | '書き直して消す';
  const replies = async (what: What, inBackup: boolean, first: '持ち主' | '家族', times: number): Promise<string[]> => {
    const w = new World(random(9));
    const [one, two] = [w.person('one'), w.person('two')];
    const [phone, other] = [await w.device(one), await w.device(two)];
    const [g, elsewhere] = [await phone.create('notes', 'family'), await phone.create('notes', 'private')];
    await phone.put(g, 'k', 0);
    if (inBackup) await phone.put(g, 'x', 'v0');
    await settle(phone, other);
    const saved = w.backup();
    await phone.put(g, 'x', 'v1');
    await settle(phone, other);
    other.offline = true;
    await phone.share(g, 'private');
    await phone.sync();
    // どの場合も、同じ回数だけ書いて送る。隠すものがなければ、家族の知らないまとまりに書く
    const at = what === '書き直して消す' ? g : elsewhere;
    await phone.put(at, 'x', 'SECRET');
    await phone.sync();
    await phone.remove(what === '消さない' ? elsewhere : g, 'x');
    await phone.sync();
    const from = w.replies.length;
    for (let i = 0; i < times; i++) {
      w.restore(saved);
      w.now += 10 * MIN;
      other.offline = false;
      await settle(...(first === '家族' ? [other, phone] : [phone, other]));
    }
    await phone.share(g, 'family');
    await settle(phone, other);
    let n = 0;
    const sync = (...ops: object[]) =>
      w.call('/v1/sync', other.key, { token: null, tab: null, now: w.now, ops: ops.map((o) => ({ uid: `probe${n++}`, at: 1, base: 0, baseVer: null, group: g, id: 'x', ...o })) });
    sync();
    w.call('/v1/history', other.key, { group: g, id: 'x', before: null });
    w.call('/v1/trash', other.key, { before: null });
    sync({ kind: 'delete' });
    sync({ kind: 'put', scope: 'family', data: 1 });
    const out = w.replies.slice(from).filter((r) => r.person === two).map((r) => r.text);
    w.end();
    assert.ok(!out.join().includes('SECRET'));
    // 通し番号は、見えない所での変更の数だけずれる（弱点として docs/design.md に書いてある）
    return out.map((t) => t.replace(/"token":"[^"]*"/g, '').replace(/"(seq|rev|born)":\d+/g, '$1'));
  };
  for (const inBackup of [true, false]) for (const first of ['持ち主', '家族'] as const) for (const times of [1, 2]) {
    const [none, removed, secret] = [await replies('消さない', inBackup, first, times), await replies('消す', inBackup, first, times), await replies('書き直して消す', inBackup, first, times)];
    const same = [none, removed].some((x) => JSON.stringify(x) === JSON.stringify(secret));
    assert.ok(same, [inBackup, first, times].join());
  }
});

test('「自分だけ」の間に、どの件で同時の書き込みが負けたかは、共有したあとの家族への返事から分からない', async () => {
  const replies = async (at: 'a' | 'b'): Promise<string[]> => {
    const w = new World(random(9));
    const [one, two] = [w.person('one'), w.person('two')];
    const [phone, mac, other] = [await w.device(one), await w.device(one), await w.device(two)];
    const g = await phone.create('notes', 'private');
    for (const id of ['a', 'b']) await phone.put(g, id, id);
    await settle(phone, mac, other);
    mac.offline = true;
    await mac.put(g, at, 'loses');
    for (const id of ['a', 'b']) await phone.put(g, id, `${id}2`);
    await phone.sync();
    mac.offline = false;
    await settle(mac, phone);
    assert.equal((await phone.cloud.history(g, at)).versions[0]!.lost, true);
    await phone.share(g, 'family');
    await settle(phone, other);
    for (const id of ['a', 'b']) await other.cloud.history(g, id);
    const out = w.replies.filter((r) => r.person === two).map((r) => r.text);
    w.end();
    assert.ok(out.join().includes('"a2"'));
    return out;
  };
  assert.deepEqual(await replies('b'), await replies('a'));
});

test('人の秘密は、本人の端末の登録の返事にだけ入る。ほかの返事、断る返事、家族の端末には出ない', async () => {
  const w = new World();
  const [one, two] = [w.person('one', true), w.person('two', true)];
  const [phone, other] = [await w.device(one), await w.device(two)];
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'a', 'x');
  await phone.remove(g, 'a');
  await phone.put(g, 'b', 'y');
  for (let i = 0; i < 2; i++) for (const d of [phone, other]) await d.sync();
  const secrets = w.app.db.all<{ id: string; secret: string }>('SELECT id, secret FROM people');
  assert.equal(new Set(secrets.map((p) => p.secret)).size, 2);
  for (const { id, secret } of secrets) assert.equal(createHash('sha256').update(`eiscloud person ${secret}`).digest('hex').slice(0, 32), id);
  const texts: string[] = [];
  const ask = (path: string, key: string | null, body: object) => void texts.push(w.app.call(path, key && `Bearer ${key}`, Buffer.from(JSON.stringify(body))).text);
  const theirs = secrets.find((p) => p.id === one)!.secret;
  for (const key of [phone.key, other.key]) {
    for (const path of ['/v1/me', '/v1/devices', '/v1/files/usage', '/v1/nothing']) ask(path, key, {});
    ask('/v1/trash', key, { before: null });
    ask('/v1/history', key, { group: g, id: 'b', before: null });
    ask('/v1/people/add', key, { name: 'three' });
    ask('/v1/codes', key, { person: one });
    ask('/v1/sync', key, { token: null, tab: null, now: w.now, ops: [] });
  }
  // 断るときに、正しい秘密を教えない
  const { code } = w.app.accounts.issueCode(one)!;
  ask('/v1/register', null, { code, name: 'd', person: one, secret: 'x'.repeat(43), servers: [] });
  ask('/v1/register', null, { code: w.app.accounts.issueRebuild('one').code, name: 'd', person: one, secret: theirs, servers: [] });
  assert.deepEqual(texts.slice(-2).map((t) => JSON.parse(t)), [{ error: 'person_taken' }, { error: 'person_exists' }]);
  // 家族が、自分の番号で登録しながら本人だと言っても、自分の秘密しか受け取らない
  ask('/v1/register', null, { code: w.app.accounts.issueCode(two)!.code, name: 'd', person: one, secret: null, servers: [] });
  const everyone = w.app.db.all<{ secret: string }>('SELECT secret FROM people').map((p) => p.secret).filter((s) => s !== secrets.find((p) => p.id === two)!.secret);
  for (const text of [...texts, ...w.replies.map((r) => r.text)]) for (const s of everyone) assert.ok(!text.includes(s), text);
  w.end();
});

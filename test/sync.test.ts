import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DAY, type Device, MIN, World, testing } from './harness.ts';
import type { ChangedError, CloudError } from '../src/client/index.ts';

async function twoDevices(scope: 'private' | 'family' = 'private') {
  const w = new World();
  const p = w.person('one');
  const a = await w.device(p);
  const b = await w.device(p);
  const g = await a.create('notes', scope);
  await a.put(g, 'x', 'v0');
  await a.sync();
  await b.sync();
  return { w, p, a, b, g };
}
const settle = async (...ds: Device[]) => {
  for (let i = 0; i < 2; i++) for (const d of ds) await d.sync();
};
const same = async (want: Record<string, unknown>, ...ds: Device[]) => {
  for (const d of ds) assert.deepEqual(await d.view(), want);
};
const history = async (d: Device, g: string, id: string) => (await d.cloud.history(g, id)).versions;

test('別々の件をオフラインで直すと、両方残る', async () => {
  const { w, a, b, g } = await twoDevices();
  await a.put(g, 'y', 'from a');
  await b.put(g, 'z', 'from b');
  await settle(a, b);
  await same({ [`${g}/x`]: 'v0', [`${g}/y`]: 'from a', [`${g}/z`]: 'from b' }, a, b);
  w.end();
});

test('同じ件を2台で直すと、あとから書いた方が残り、負けた方は履歴に残る（届いた順には関係ない）', async () => {
  for (const order of ['ab', 'ba']) {
    const { w, a, b, g } = await twoDevices();
    await a.put(g, 'x', 'first');
    w.now += MIN;
    await b.put(g, 'x', 'second');
    await settle(...(order === 'ab' ? [a, b] : [b, a]));
    await same({ [`${g}/x`]: 'second' }, a, b);
    const lost = (await history(a, g, 'x')).filter((v) => v.lost);
    assert.deepEqual(lost.map((v) => v.data), ['first']);
    w.end();
  }
});

test('時計が進んだ端末も、遅れた端末も、ずっと勝ち続けたり負け続けたりしない', async () => {
  for (const skew of [400 * DAY, -400 * DAY]) {
    const { w, a, b, g } = await twoDevices();
    a.skew = skew;
    for (let i = 0; i < 4; i++) {
      const [first, second] = i % 2 ? [a, b] : [b, a];
      await first.put(g, 'x', `early ${i}`);
      w.now += MIN;
      await second.put(g, 'x', `late ${i}`);
      await settle(...(i < 2 ? [a, b] : [b, a]));
      await same({ [`${g}/x`]: `late ${i}` }, a, b);
    }
    w.end();
  }
});

test('相手の版を見てから直した方は、時刻に関係なく勝つ', async () => {
  const { w, a, b, g } = await twoDevices();
  await a.put(g, 'x', 'a1');
  await settle(a, b);
  b.skew = 0;
  await b.put(g, 'x', 'b1');
  b.skew = 30 * DAY; // 書いたあとに時計が進み、「30日前に書いた」ことになってしまう
  await settle(b, a);
  await same({ [`${g}/x`]: 'b1' }, a, b);
  w.end();
});

test('片方が消し、片方が直したら、順番に関係なく残る', async () => {
  for (const order of ['ab', 'ba']) for (const late of ['delete', 'edit']) {
    const { w, a, b, g } = await twoDevices();
    if (late === 'edit') await a.remove(g, 'x');
    await b.put(g, 'x', 'edited');
    if (late === 'delete') await a.remove(g, 'x');
    await settle(...(order === 'ab' ? [a, b] : [b, a]));
    await same({ [`${g}/x`]: 'edited' }, a, b);
    w.end();
  }
});

test('直してから消した端末と、別に直した端末があっても、別に直した方が残る', async () => {
  for (const order of ['ab', 'ba']) for (const first of ['a', 'b']) {
    const { w, a, b, g } = await twoDevices();
    if (first === 'b') await b.put(g, 'x', 'keep me');
    await a.put(g, 'x', 'typo');
    if (first === 'a') await b.put(g, 'x', 'keep me');
    await a.remove(g, 'x');
    await settle(...(order === 'ab' ? [a, b] : [b, a]));
    await same({ [`${g}/x`]: 'keep me' }, a, b);
    w.end();
  }
});

test('送っている最中に書き、まだ画面に出ていない直しが届いてから消しても、その直しは残る', async () => {
  const { w, a, b, g } = await twoDevices();
  await b.put(g, 'x', 'unseen by a');
  await b.sync();
  a.afterReply = async () => {
    a.afterReply = null;
    await a.put(g, 'x', 'typing'); // 画面には、この先もこれが出ている
  };
  await a.sync();
  await a.put(g, 'x', 'typing');
  a.offline = true;
  await a.remove(g, 'x');
  a.offline = false;
  await settle(a, b);
  await same({ [`${g}/x`]: 'unseen by a' }, a, b);
  w.end();
});

test('消したものはゴミ箱から、前の版は履歴から戻せる。30日を過ぎると中身が消える', async () => {
  const { w, a, b, g } = await twoDevices();
  await a.put(g, 'x', 'v1');
  await a.sync();
  await a.remove(g, 'x');
  await settle(a, b);
  await same({}, a, b);

  w.now += 29 * DAY;
  w.app.room.sweep();
  const [trashed] = (await b.cloud.trash()).items;
  assert.equal(trashed!.data, 'v1');
  await b.cloud.restore(trashed!, 'private');
  await settle(b, a);
  await same({ [`${g}/x`]: 'v1' }, a, b);
  assert.deepEqual((await b.cloud.trash()).items, []);

  const old = (await history(a, g, 'x')).find((v) => v.data === 'v0')!;
  await a.cloud.restore(old, 'private');
  await settle(a, b);
  await same({ [`${g}/x`]: 'v0' }, a, b);

  await a.remove(g, 'x');
  await a.sync();
  w.now += 30 * DAY + MIN;
  assert.deepEqual((await a.cloud.trash()).items, []);
  assert.deepEqual(await history(a, g, 'x'), []);
  w.app.room.sweep();
  assert.equal(w.app.db.get<{ n: number }>('SELECT count(*) AS n FROM versions')!.n, 0);
  w.end();
});

test('長く直していなかった件も、直してから30日は前の版が残る', async () => {
  const { w, a, g } = await twoDevices();
  w.now += 300 * DAY;
  await a.put(g, 'x', 'v1');
  await a.sync();
  w.now += 29 * DAY;
  w.app.room.sweep();
  assert.deepEqual((await history(a, g, 'x')).map((v) => v.data), ['v0']);
  w.end();
});

test('30日より長くオフラインだった端末は、消えたものを生き返らせず、新しく書いたものは失わない', async () => {
  const { w, a, b, g } = await twoDevices();
  await a.put(g, 'gone', 'old');
  await a.put(g, 'edited', 'old');
  await settle(a, b);
  await b.put(g, 'edited', 'written while away');
  await b.put(g, 'new', 'also written while away');
  await a.remove(g, 'gone');
  await a.remove(g, 'edited');
  await a.sync();
  w.now += 90 * DAY;
  w.app.room.sweep();
  await settle(b, a);
  await same({ [`${g}/edited`]: 'written while away', [`${g}/new`]: 'also written while away', [`${g}/x`]: 'v0' }, a, b);
  w.end();
});

test('返事だけが届かず、長くたってから同じ変更を送り直しても、1回分になる', async () => {
  for (const days of [0, 40, 500]) {
    const { w, a, b, g } = await twoDevices();
    a.fault = () => 'drop_reply';
    await a.put(g, 'y', 'once');
    await a.put(g, 'y', 'twice');
    assert.equal(await a.cloud.sync(), 'offline');
    assert.equal(await a.cloud.pendingCount(), 2);
    await b.sync();
    await b.remove(g, 'y');
    await b.sync();
    w.now += days * DAY;
    w.app.room.sweep();
    a.fault = () => 'none';
    await a.reopen();
    await settle(a, b);
    await same({ [`${g}/x`]: 'v0' }, a, b);
    assert.equal(await a.cloud.pendingCount(), 0);
    w.end();
  }
});

test('続けて書いた分はまとめて送るが、間にある共有の切り替えは追い越さない', async () => {
  const w = new World();
  const me = await w.device(w.person('one'), { mergeMs: MIN });
  const family = await w.device(w.person('two'));
  const g = await me.create('notes', 'family');
  await me.put(g, 'x', 'open');
  await me.share(g, 'private');
  await me.put(g, 'x', 'typing');
  await me.put(g, 'x', 'secret');
  assert.equal(await me.cloud.pendingCount(), 2); // まとまりを作る、最後の1つ
  await me.sync();
  await family.sync();
  assert.deepEqual(await family.view(), {});
  assert.deepEqual(await me.view(), { [`${g}/x`]: 'secret' });
  w.end();
});

test('大きなデータも、何回かに分けて全部届く。大きすぎる件は、書いた時点で断る', async () => {
  const { w, a, b, g } = await twoDevices();
  const big = 'あ'.repeat(80_000);
  for (let i = 0; i < 20; i++) await a.put(g, `big${i}`, big);
  await a.cloud.write((x) => { for (let i = 0; i < 1200; i++) x.put(g, `s${i}`, i); });
  await settle(a, b);
  assert.equal(Object.keys(await b.view()).length, 1221);
  await assert.rejects(a.put(g, 'x', 'あ'.repeat(90_000)), (e: CloudError) => e.code === 'too_large');
  w.end();
});

test('はじめての端末が何ページも受け取っている途中で消えた件も、残らない', async () => {
  const { w, p, a, g } = await twoDevices();
  await a.cloud.write((x) => { for (let i = 0; i < 1200; i++) x.put(g, `s${i}`, i); });
  await a.sync();
  const late = await w.device(p);
  late.afterReply = async () => {
    late.afterReply = null; // 1ページ目を受け取ったところ
    await a.remove(g, 's0');
    await a.sync();
  };
  await late.sync();
  assert.deepEqual(await late.view(), await a.view());
  w.end();
});

test('知らないサービスの、好きな形の中身を、クラウドを直さずに預かれる', async () => {
  const w = new World();
  const p = w.person('one');
  const a = await w.device(p);
  const b = await w.device(p);
  // メモ：本文が1件、行も1件ずつ。親と並び順は中身で表す
  const memo = await a.cloud.write((x) => {
    const g = x.createGroup('notes', 'private');
    x.put(g, 'memo', { title: '買うもの' });
    x.put(g, 'l1', { parent: 'memo', order: 'a', text: '牛乳', done: false });
    x.put(g, 'l2', { parent: 'memo', order: 'b', text: 'たまご', done: true });
    return g;
  });
  // まったく別の形：入れ子の配列、数、null
  const stars = await b.cloud.write((x) => {
    const g = x.createGroup('star-map-2', 'family');
    x.put(g, 'p1', [[1.5, -2], [null, { mag: 0.03 }]]);
    x.put(g, 'p2', null);
    return g;
  });
  await settle(a, b);
  for (const d of [a, b]) {
    assert.equal((await d.cloud.items('notes', memo)).length, 3);
    const got = await d.view('star-map-2');
    assert.deepEqual(got, { [`${stars}/p1`]: [[1.5, -2], [null, { mag: 0.03 }]], [`${stars}/p2`]: null });
  }
  await a.cloud.write((x) => { x.remove(memo, 'l1'); x.put(stars, 'p2', 7); });
  await settle(a, b);
  assert.equal((await b.cloud.items('notes')).length, 2);
  assert.equal((await b.view('star-map-2'))[`${stars}/p2`], 7);
  w.end();
});

test('オンラインだけの動き：書けたら届いている。つながらなければ、書けていないとはっきり返す', async () => {
  const w = new World();
  const p = w.person('one');
  let saved: never | null = null;
  const keys = { load: () => saved, save: (v: unknown) => void (saved = v as never) };
  const lan = await w.device(p, { mode: 'online', keys });
  const phone = await w.device(p);
  const g = await lan.create('notes', 'private');
  await lan.put(g, 'x', 'one');
  await phone.sync();
  assert.deepEqual(await phone.view(), { [`${g}/x`]: 'one' });
  // 見ていた版と違えば、送る前に断る
  await assert.rejects(lan.cloud.write((t) => t.putIf(g, 'x', 'no', null)), { code: 'changed' });
  assert.deepEqual([await lan.cloud.pendingCount(), await lan.cloud.item(g, 'y')], [0, { state: 'unknown', why: 'missing' }]);

  lan.offline = true;
  const failed = await lan.put(g, 'x', 'two').then(() => null, (e: unknown) => e as { code: string; maybeSaved: boolean; retry(): Promise<void> });
  assert.equal(failed!.code, 'offline');
  assert.deepEqual(await lan.view(), { [`${g}/x`]: 'one' });
  assert.equal(await lan.cloud.pendingCount(), 0);

  // 返事だけが届かなかったとき：もう一度送っても二重にならない
  lan.offline = false;
  lan.fault = () => 'drop_reply';
  const unsure = await lan.put(g, 'x', 'three').then(() => null, (e: unknown) => e as typeof failed);
  assert.equal(unsure!.maybeSaved, true);
  lan.fault = () => 'none';
  await unsure!.retry();
  await phone.sync();
  assert.deepEqual(await phone.view(), { [`${g}/x`]: 'three' });
  assert.equal((await phone.cloud.history(g, 'x')).versions.length, 1);
  w.end();
});

test('サーバーが重い切り替えの途中で区切り、そこまでの結果だけを返しても、残りを送り直して、書いた順に全部届く', async () => {
  const w = new World();
  const owner = w.person('one');
  const [phone, mac, other] = [await w.device(owner), await w.device(owner), await w.device(w.person('two'))];
  const groups: string[] = [];
  for (let n = 0; n < 3; n++) groups.push(await phone.create('notes', 'private'));
  await phone.sync();
  // 消した件も、切り替えのときに全部見る。3つのまとまりで、合わせて3万件
  for (const g of groups) {
    w.app.db.run(`WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 10000)
      INSERT INTO items SELECT ?, 'gone' || i, NULL, 1, 'v', 1, i, i, NULL, ?, 1, 0, i, 'w', 0, NULL FROM c`, g, owner);
  }
  for (const [n, g] of groups.entries()) {
    await phone.put(g, 'x', `first ${n}`);
    await phone.share(g, 'family');
    await phone.put(g, 'y', `after ${n}`);
  }
  const answered: [ops: number, results: number][] = [];
  const call = w.call.bind(w);
  w.call = (path, key, body) => {
    const res = call(path, key, body);
    if (path === '/v1/sync') answered.push([(body as { ops: unknown[] }).ops.length, (res.body as { results: unknown[] }).results.length]);
    return res;
  };
  await phone.sync();
  const [first, second] = answered;
  assert.ok(first![1] > 0 && first![1] < first![0], `${answered}`); // 区切られた
  assert.deepEqual(second, [first![0] - first![1], first![0] - first![1]]);
  assert.deepEqual([await phone.cloud.pendingCount(), await phone.cloud.held()], [0, []]);
  await settle(mac, other);
  await same(Object.fromEntries(groups.flatMap((g, n) => [[`${g}/x`, `first ${n}`], [`${g}/y`, `after ${n}`]])), phone, mac, other);
  for (const g of groups) assert.deepEqual((await history(phone, g, 'x')).length, 0);
  w.end();
});

test('見ていた版のままのときだけ、書く、消す。1つでも変わっていたら、一緒に頼んだものも書かず、どれだったかが分かる', async () => {
  const { w, a, b, g } = await twoDevices();
  const ver = async (d: Device, id: string) => {
    const got = await d.cloud.item(g, id);
    return got.state === 'here' ? got.item.ver : null;
  };
  const v0 = (await ver(a, 'x'))!;
  assert.equal(await ver(b, 'x'), v0);
  assert.equal((await a.cloud.items('notes'))[0]!.ver, v0);

  // 書いた版は、サーバーに入っても変わらず、別の端末にも同じ版で届く
  w.now += MIN;
  const v1 = await a.cloud.write((t) => t.putIf(g, 'x', 'v1', v0));
  assert.notEqual(v1, v0);
  assert.equal(await ver(a, 'x'), v1);
  await settle(a, b);
  assert.deepEqual([await ver(a, 'x'), await ver(b, 'x')], [v1, v1]);

  const before = [await b.view(), await b.cloud.pendingCount()];
  await assert.rejects(b.cloud.write((t) => {
    t.put(g, 'new', 1);
    t.putIf(g, 'x', 'old', v0);
    t.removeIf(g, 'x', v0);
    t.removeIf(g, 'nothing', v0);
    t.putIf(g, 'y', 1, null);
    t.share(g, 'family');
  }), (e: ChangedError) => {
    assert.equal(e.code, 'changed');
    assert.deepEqual(e.items, [{ group: g, id: 'x' }, { group: g, id: 'nothing' }]);
    return true;
  });
  await assert.rejects(b.cloud.write((t) => t.putIf(g, 'x', 'there', null)), { code: 'changed' });
  assert.deepEqual([await b.view(), await b.cloud.pendingCount()], before);

  // 同じ write の中では、先に頼んだものを見る。続けて書いた分をまとめても、いまの版が分かる
  w.now += MIN;
  await b.cloud.write((t) => {
    const y = t.putIf(g, 'y', 1, null);
    const next = t.putIf(g, 'y', 2, y);
    t.removeIf(g, 'x', v1);
    t.putIf(g, 'x', 'again', null);
    t.putIf(g, 'y', 3, next);
  });
  await settle(b, a);
  await same({ [`${g}/x`]: 'again', [`${g}/y`]: 3 }, a, b);
  await b.cloud.write((t) => t.removeIf(g, 'y', 'x'.repeat(32))).then(() => assert.fail(), (e: CloudError) => assert.equal(e.code, 'changed'));
  w.end();
});

test('まだ届いていない版があるのを知らずに、見ていた版のまま消しても、届いていなかった版は残る', async () => {
  const { w, a, b, g } = await twoDevices();
  const [seen] = await b.cloud.items('notes');
  w.now += MIN;
  await a.put(g, 'x', '新しい');
  await a.sync();
  w.now += MIN;
  await b.cloud.write((t) => t.removeIf(g, 'x', seen!.ver));
  await settle(b, a);
  await same({ [`${g}/x`]: '新しい' }, a, b);
  // 書いたときは、あとから書いたほうが残り、負けたほうは履歴にある
  const now = (await b.cloud.items('notes'))[0]!.ver;
  w.now += MIN;
  await a.put(g, 'x', 'a');
  await a.sync();
  w.now += MIN;
  await b.cloud.write((t) => t.putIf(g, 'x', 'b', now));
  await settle(b, a);
  await same({ [`${g}/x`]: 'b' }, a, b);
  assert.deepEqual((await history(a, g, 'x')).filter((v) => v.lost).map((v) => v.data), ['a']);
  w.end();
});

test('件がないとき、消した印を見たのか、見えないだけなのかを、分けて答える', async () => {
  const w = new World();
  const [one, two] = [w.person('one'), w.person('two')];
  const [a, b, c] = [await w.device(one), await w.device(one), await w.device(two)];
  const none = (why: string) => ({ state: 'unknown', why });
  const g = await a.create('notes', 'family');
  const [x, y] = ['x', 'y'];
  await a.put(g, x, 1);
  await a.put(g, y, 1);
  assert.deepEqual(await b.cloud.item(g, x), none('receiving')); // まだ1度も受け取っていない
  await settle(a, b, c);
  for (const d of [a, b, c]) assert.deepEqual((await d.cloud.item(g, x)), { state: 'here', item: (await d.cloud.items('notes')).find((i) => i.id === x) });
  assert.deepEqual(await c.cloud.item(g, 'z'), none('missing'));
  assert.deepEqual(await c.cloud.item(`${one}.${'0'.repeat(32)}`, x), none('hidden'));

  await a.remove(g, x);
  assert.deepEqual(await a.cloud.item(g, x), { state: 'removed', pending: true });
  assert.equal((await b.cloud.item(g, x)).state, 'here');
  await settle(a, b, c);
  for (const d of [a, b, c]) assert.deepEqual(await d.cloud.item(g, x), { state: 'removed', pending: false });

  // 見えなくなったのは、消えたのではない。その間に消えていても、家族には分からない
  await a.share(g, 'private');
  await settle(a, b, c);
  assert.deepEqual([await c.cloud.item(g, y), await c.cloud.item(g, x)], [none('hidden'), none('hidden')]);
  await a.remove(g, y);
  await a.share(g, 'family');
  await settle(a, b, c);
  assert.deepEqual([await c.cloud.item(g, y), await c.cloud.item(g, x)], [none('missing'), none('missing')]);
  assert.deepEqual(await b.cloud.item(g, y), { state: 'removed', pending: false });

  // 登録し直すと、それより前に消した印は届かない。受け取り終えるまでは、そうだと分かる
  await a.cloud.forget();
  assert.deepEqual(await a.cloud.item(g, y), none('receiving'));
  await a.register();
  await a.sync();
  assert.deepEqual(await a.cloud.item(g, y), none('missing'));
  w.end();
});

test('何ページも受け取っている途中は、手元にない件を「まだ受け取り終えていない」と答える', async () => {
  const { w, p, a, b, g } = await twoDevices();
  await a.cloud.write((x) => { for (let i = 0; i < 1200; i++) x.put(g, `s${i}`, i); });
  await a.sync();
  const why = async (d: Device) => {
    const got = await d.cloud.item(g, 's1199');
    return got.state === 'unknown' ? got.why : got.state;
  };
  for (const d of [b, await w.device(p)]) {
    const seen: string[] = [];
    d.afterReply = async () => void seen.push(await why(d));
    await d.sync();
    seen.shift(); // 1ページ目を記録に入れる前
    assert.deepEqual(new Set(seen), new Set(['receiving']));
    assert.equal(await why(d), 'here');
  }
  w.end();
});

// 型の検査を通らない呼び出しで、版の確認が黙って外れないように。Rust 版では起きない
test('putIf と removeIf は、見ていた版を省くと断る', { skip: testing.client !== 'ts' }, async () => {
  const w = new World();
  const d = await w.device(w.person('one'));
  const g = await d.create('notes', 'private');
  await d.put(g, 'x', 'one');
  const none = undefined as unknown as string;
  await assert.rejects(d.cloud.write((t) => t.putIf(g, 'x', 'two', none)), { code: 'invalid' });
  await assert.rejects(d.cloud.write((t) => t.removeIf(g, 'x', none)), { code: 'invalid' });
  assert.deepEqual(await d.view(), { [`${g}/x`]: 'one' });
  w.end();
});

/** 消した印を [件の ID, ver, was] の形で全部読む */
const removed = async (d: Device, g: string) => {
  const marks: [string, string, string | null][] = [];
  const whole = await d.cloud.eachRemoved(g, (...m) => marks.push(m));
  return { whole, marks: marks.sort(([a], [b]) => (a < b ? -1 : 1)) };
};
const verOf = async (d: Device, id: string) => (await d.cloud.items('notes')).find((i) => i.id === id)!.ver;
const removeAs = (d: Device, g: string, id: string, seen: string, uid: string) => d.cloud.write((w) => w.removeIfAs(g, id, seen, uid));

test('番号を決めて消した印は、届く前も、届いたあとも、別の端末でも、同じ番号になる', async () => {
  const { w, a, b, g } = await twoDevices();
  const v0 = await verOf(a, 'x');
  a.offline = true;
  await removeAs(a, g, 'x', v0, 'del-1');
  const want = { whole: true, marks: [['x', 'del-1', v0]] };
  assert.deepEqual(await removed(a, g), want);
  await a.remove(g, 'x'); // 続けて消しても、印の番号は、はじめの削除のもの
  assert.deepEqual(await removed(a, g), want);
  a.offline = false;
  await a.sync();
  assert.deepEqual(await removed(a, g), want);
  await b.sync();
  assert.deepEqual(await removed(b, g), want);
  await a.remove(g, 'x'); // もう印がある件を消しても、印は変わらない
  assert.deepEqual(await removed(a, g), want);
  await settle(a, b);
  assert.deepEqual(await removed(b, g), want);
  w.end();
});

test('送れていない書き込みの上に消すと、届くまで was は分からない', async () => {
  const { w, a, b, g } = await twoDevices();
  a.offline = true;
  await a.put(g, 'x', 'v1');
  const v1 = await verOf(a, 'x');
  await removeAs(a, g, 'x', v1, 'del-1');
  assert.deepEqual((await removed(a, g)).marks, [['x', 'del-1', null]]);
  a.offline = false;
  await a.sync();
  await b.sync();
  for (const d of [a, b]) assert.deepEqual((await removed(d, g)).marks, [['x', 'del-1', v1]]);
  w.end();
});

test('消す前の版より新しい版が先に届くと、was は分からず、届いた削除は何も消さない', async () => {
  const { w, a, b, g } = await twoDevices();
  const v0 = await verOf(a, 'x');
  await b.put(g, 'x', 'unseen by a');
  await b.sync();
  a.afterReply = async () => {
    a.afterReply = null; // b の版が返ってきて、まだ記録に入れていない
    await removeAs(a, g, 'x', v0, 'del-1');
    a.offline = true;
  };
  await a.cloud.sync();
  assert.deepEqual((await removed(a, g)).marks, [['x', 'del-1', null]]);
  a.offline = false;
  await settle(a, b);
  for (const d of [a, b]) assert.deepEqual((await removed(d, g)).marks, []);
  await same({ [`${g}/x`]: 'unseen by a' }, a, b);
  w.end();
});

test('手元にない件を消すと、届くまで was は分からず、届いても印はできない', async () => {
  const { w, a, g } = await twoDevices();
  a.offline = true;
  await a.cloud.write((x) => x.remove(g, 'none'));
  assert.deepEqual((await removed(a, g)).marks.map(([id, , was]) => [id, was]), [['none', null]]);
  a.offline = false;
  await a.sync();
  assert.deepEqual((await removed(a, g)).marks, []);
  w.end();
});

test('online の動きでは、送っている最中の削除の was は分からない', async () => {
  const w = new World();
  let saved: never | null = null;
  const keys = { load: () => saved, save: (v: unknown) => void (saved = v as never) };
  const d = await w.device(w.person('one'), { mode: 'online', keys });
  const g = await d.create('notes', 'private');
  await d.put(g, 'x', 'v0');
  const during: (string | null)[] = [];
  d.onArrive = async () => {
    d.onArrive = null;
    await d.cloud.eachRemoved(g, (_, __, was) => during.push(was));
    return () => {};
  };
  await d.remove(g, 'x');
  assert.deepEqual(during, [null]);
  w.end();
});

test('作り直した件は、消した印に出ない', async () => {
  const { w, a, b, g } = await twoDevices();
  await a.remove(g, 'x');
  await a.put(g, 'x', 'again'); // 削除も書き直しも、送れていない
  assert.deepEqual((await removed(a, g)).marks, []);
  await settle(a, b);
  await a.remove(g, 'x');
  await settle(a, b);
  await a.put(g, 'x', 'once more'); // 印は届いていて、書き直しは送れていない
  assert.deepEqual((await removed(a, g)).marks, []);
  await settle(a, b);
  for (const d of [a, b]) assert.deepEqual((await removed(d, g)).marks, []);
  w.end();
});

test('番号を決めて消すとき、版が違う、番号の形が違う、番号が送信待ちにあれば、何も書かない', async () => {
  const { w, a, g } = await twoDevices();
  await a.put(g, 'y', 'v0');
  await a.sync();
  const [x, y] = [await verOf(a, 'x'), await verOf(a, 'y')];
  a.offline = true;
  const both = (seen: string, uid: string) => a.cloud.write((t) => {
    t.put(g, 'z', 'new');
    t.removeIfAs(g, 'x', seen, uid);
  });
  await assert.rejects(both('stale', 'del-1'), { code: 'changed' });
  for (const uid of ['', 'a b', 'a'.repeat(65)]) await assert.rejects(both(x, uid), { code: 'invalid' });
  await assert.rejects(a.cloud.write((t) => {
    t.removeIfAs(g, 'x', x, 'del-1');
    t.removeIfAs(g, 'y', y, 'del-1');
  }), { code: 'invalid' });
  assert.equal(await a.cloud.pendingCount(), 0);

  await removeAs(a, g, 'x', x, 'del-1');
  await assert.rejects(a.cloud.write((t) => {
    t.put(g, 'z', 'new');
    t.removeIfAs(g, 'y', y, 'del-1');
  }), { code: 'invalid' });
  assert.equal(await a.cloud.pendingCount(), 1);
  assert.deepEqual(await a.view(), { [`${g}/y`]: 'v0' });
  w.end();
});

test('見えないまとまりと、受け取り終えていないまとまりの消した印は、false', async () => {
  const { w, p, a, g } = await twoDevices();
  const other = await w.device(w.person('two'));
  await other.sync();
  assert.deepEqual(await removed(other, g), { whole: false, marks: [] });

  await a.remove(g, 'x');
  await a.cloud.write((x) => { for (let i = 0; i < 1200; i++) x.put(g, `s${i}`, i); });
  await a.sync();
  const late = await w.device(p);
  const seen: boolean[] = [];
  late.afterReply = async () => void seen.push((await removed(late, g)).whole);
  await late.sync();
  seen.shift(); // 1ページ目を記録に入れる前
  assert.ok(seen.length > 0);
  assert.deepEqual(new Set(seen), new Set([false]));
  assert.equal((await removed(late, g)).whole, true);
  w.end();
});

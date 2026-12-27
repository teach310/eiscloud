import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { KeyStore, NotSavedError } from '../src/client/index.ts';
import { MemoryStore } from '../src/client/store.ts';
import { Device, World } from './harness.ts';

/** 同じブラウザの、もう1つのタブ */
async function tabOf(d: Device): Promise<Device> {
  const t = new Device(d.world, d.person, { store: d.store });
  await t.reopen();
  return t;
}
/** 端末に残さない動きのタブ。鍵だけを共有する */
function lanTabs(w: World, person: string) {
  let me: ReturnType<KeyStore['load']> = null;
  const keys: KeyStore = { load: () => me, save: (v) => void (me = v) };
  return async (): Promise<Device> => {
    const t = new Device(w, person, { mode: 'online', keys, store: new MemoryStore() });
    await t.reopen();
    if (!me) await t.register();
    return t;
  };
}
const code = (w: World, person: string) => w.app.accounts.issueCode(person)!.code;

test('forget で消したデータは、開いている別のタブの同期や書き込みで戻らず、次に登録した人にも見えない', async () => {
  const w = new World();
  const two = w.person('two');
  const tab1 = await w.device(w.person('one'));
  const g = await tab1.create('notes', 'private');
  await tab1.put(g, 'x', 'SECRET');
  await tab1.sync();
  const tab2 = await tabOf(tab1);
  await tab2.sync();
  await tab1.cloud.forget();
  await assert.rejects(tab2.put(g, 'y', 'SECRET'), { code: 'unregistered' });
  await assert.rejects(tab2.create('notes', 'private'), { code: 'unregistered' });
  assert.equal(await tab2.cloud.sync(), 'unregistered');
  assert.deepEqual([await tab1.view(), tab2.cloud.person, await tab1.cloud.pendingCount()], [{}, null, 0]);
  await tab1.cloud.register(code(w, two), 'x');
  await assert.rejects(tab2.put(g, 'y', 'SECRET')); // 二人目が登録したあとも、前の人として書けない
  tab1.offline = true;
  await tab1.cloud.sync();
  assert.deepEqual(await tab1.view(), {});
  tab1.offline = false;
  await tab1.sync();
  await tab2.sync();
  assert.deepEqual([await tab1.view(), await tab2.view(), tab2.cloud.person], [{}, {}, two]);
  w.end();
});

test('送信中に forget しても、別の人が登録しても、遅れて届いた返事は書き込まれない', async () => {
  for (const next of ['なし', '同じタブで別の人', '別のタブで別の人']) for (const rewound of [false, true]) {
    const w = new World();
    const two = w.person('two');
    const tab1 = await w.device(w.person('one'));
    const tab2 = await tabOf(tab1);
    const g = await tab1.create('notes', 'private');
    const saved = w.backup();
    await tab1.put(g, 'x', 'SECRET');
    if (rewound) {
      await tab1.sync();
      w.restore(saved); // 送り直しの途中で消された場合
    }
    let calls = 0;
    tab1.afterReply = async () => {
      if (++calls !== (rewound ? 4 : 1)) return;
      tab1.afterReply = null;
      await tab2.cloud.forget();
      if (next !== 'なし') await (next === '同じタブで別の人' ? tab1 : tab2).cloud.register(code(w, two), 'x');
      // このあとの同期で消えるのを、確認の前に起こさない
      tab1.offline = true;
    };
    await tab1.cloud.sync();
    assert.equal(tab1.afterReply, null);
    assert.deepEqual([await tab1.view(), await tab1.cloud.pendingCount(), await tab1.cloud.held()], [{}, 0, []], next);
    const left = await tab1.store.tx('readonly', async (tx) => JSON.stringify([await tx.all('items'), await tx.all('groups'), await tx.all('outbox')]));
    assert.equal(left, '[[],[],[]]');
    w.end();
  }
});

test('オンラインだけの動きで、2つ目のタブを開いても、「自分だけ」に戻したものは前のタブから消える', async () => {
  const w = new World();
  const phone = await w.device(w.person('one'));
  const open = lanTabs(w, w.person('two'));
  const t1 = await open();
  const g = await phone.create('notes', 'family');
  await phone.put(g, 'x', 'shared');
  await phone.sync();
  await t1.sync();
  const t0 = await open();
  await t0.sync();
  await phone.share(g, 'private');
  await phone.sync();
  const t2 = await open();
  for (let i = 0; i < 2; i++) await t2.sync(); // 新しいタブが先に進む
  for (const t of [t0, t1]) {
    await t.sync();
    assert.deepEqual([await t.view(), await t.groups()], [{}, []]);
  }
  w.end();
});

test('オンラインだけの動きで、別のタブが forget したり、別の人が登録したりしたら、前の人のデータを出さない', async () => {
  const w = new World();
  const one = w.person('one');
  const two = w.person('two');
  const open = lanTabs(w, one);
  const t1 = await open();
  const g = await t1.create('notes', 'private');
  await t1.put(g, 'x', 'SECRET');
  const t2 = await open();
  await t2.sync();
  await t1.cloud.forget();
  await assert.rejects(t2.put(g, 'y', 'z'));
  assert.equal(await t2.cloud.sync(), 'unregistered');
  assert.deepEqual(await t2.view(), {});
  const t3 = await open(); // 同じ人がまた登録する
  await t3.sync();
  await t3.cloud.forget();
  await t2.cloud.register(code(w, two), 'x');
  await t3.sync();
  assert.deepEqual([await t3.view(), t3.cloud.person], [{}, two]);
  w.end();
});

test('オンラインだけの動きで、返事が切れて画面に出ていない書き込みは、共有しても家族に見えない', async () => {
  const w = new World();
  const lan = await lanTabs(w, w.person('one'))();
  const other = await w.device(w.person('two'));
  const g = await lan.create('notes', 'private');
  lan.fault = () => 'drop_reply';
  await assert.rejects(lan.put(g, 'x', 'SECRET'), { code: 'offline', maybeSaved: true });
  lan.fault = () => 'none';
  assert.deepEqual(await lan.view(), {});
  await assert.rejects(lan.share(g, 'family'), { code: 'unseen' });
  assert.deepEqual(await lan.view(), { [`${g}/x`]: 'SECRET' }); // 届いていたことが、ここで分かる
  await lan.remove(g, 'x');
  await lan.share(g, 'family');
  await other.sync();
  assert.deepEqual([await other.groups(), await other.view(), (await other.cloud.trash()).items], [[g], {}, []]);
  w.end();
});

test('オンラインだけの動きで、別のタブの、まだ見ていない書き込みを消したり、共有したりしない', async () => {
  const w = new World();
  const open = lanTabs(w, w.person('one'));
  const other = await w.device(w.person('two'));
  const t1 = await open();
  const g = await t1.create('notes', 'private');
  await t1.put(g, 'x', 'v1');
  const t2 = await open();
  await t2.sync();
  await t1.put(g, 'x', 'SECRET');
  await assert.rejects(t2.share(g, 'family'), { code: 'unseen' });
  await other.sync();
  assert.deepEqual(await other.groups(), []);
  await t1.put(g, 'x', 'v3');
  await t2.remove(g, 'x');
  await t1.sync();
  assert.deepEqual(await t1.view(), { [`${g}/x`]: 'v3' });
  w.end();
});

test('オンラインだけの画面が、別の端末の削除で生き返った版を見ないまま共有しても、家族に届かない', async () => {
  const w = new World();
  const one = w.person('one');
  const lan = await lanTabs(w, one)();
  const [phone, mac, pc] = [await w.device(one), await w.device(one), await w.device(one)];
  const other = await w.device(w.person('two'));
  const g = await lan.create('notes', 'private');
  for (const d of [phone, mac, pc]) await d.sync();
  await phone.put(g, 'x', 'SECRET');
  await mac.put(g, 'x', 'newer');
  for (const d of [mac, pc, phone]) await d.sync(); // SECRET は負けて履歴に入る
  await lan.sync();
  assert.deepEqual(await lan.view(), { [`${g}/x`]: 'newer' });
  await pc.remove(g, 'x');
  await pc.sync(); // pc が見ていない SECRET が代わりに残る
  await assert.rejects(lan.share(g, 'family'), { code: 'unseen' });
  await other.sync();
  assert.deepEqual([await other.groups(), await other.view()], [[], {}]);
  assert.deepEqual(await lan.view(), { [`${g}/x`]: 'SECRET' });
  w.end();
});

test('オンラインだけの画面で、送る間に別のタブが登録し直しても、「書けなかった」と返した共有はあとから送られない', async () => {
  const w = new World();
  const open = lanTabs(w, w.person('one'));
  const [tab1, tab2] = [await open(), await open()];
  const other = await w.device(w.person('two'));
  const g = await tab1.create('notes', 'private');
  await tab1.put(g, 'x', 'SECRET');
  tab1.onArrive = async () => {
    tab1.onArrive = null;
    await tab2.cloud.forget();
    await tab2.register();
    throw new Error('offline'); // 共有はサーバーに届かなかった
  };
  await assert.rejects(tab1.share(g, 'family'), { code: 'unregistered' });
  assert.equal(await tab1.cloud.pendingCount(), 0);
  for (const d of [tab1, other]) await d.sync();
  assert.deepEqual(await other.view(), {});
  assert.equal((await tab1.cloud.groups('notes'))[0]!.scope, 'private');
  w.end();
});

test('オンラインだけの画面で失敗した変更は、別の人が登録し直したあとに retry しても送られない', async () => {
  for (const noticed of [false, true]) {
    const w = new World();
    const [one, two] = [w.person('one'), w.person('two')];
    const open = lanTabs(w, one);
    const [tab1, tab2] = [await open(), await open()];
    const g = await tab1.create('notes', 'private');
    tab1.fault = () => 'drop_request';
    const lost: NotSavedError[] = [];
    for (const write of [() => tab1.put(g, 'x', 'SECRET'), () => tab1.share(g, 'family'), () => tab1.create('SECRET'.toLowerCase(), 'private')]) {
      await assert.rejects(write(), (e: NotSavedError) => lost.push(e) > 0 && e.code === 'offline');
    }
    tab1.fault = () => 'none';
    await tab2.cloud.forget();
    await tab2.cloud.register(code(w, two), 'test');
    if (noticed) await tab1.sync(); // 人が替わったことに、もう気づいている
    const sent: unknown[] = [];
    tab1.onArrive = async (_, body) => (sent.push(...((body as { ops?: unknown[] }).ops ?? [])), () => undefined);
    for (const e of lost) await assert.rejects(e.retry(), { code: 'unregistered' });
    assert.equal(await tab1.cloud.pendingCount(), 0);
    for (const d of [tab1, tab2]) await d.sync();
    assert.deepEqual(sent, []); // 次の人の鍵で、前の人の中身を送っていない
    assert.deepEqual([await tab1.groups(), await tab2.groups()], [[], []]);
    assert.deepEqual(w.app.db.all<{ scope: string }>('SELECT scope FROM groups').map((x) => x.scope), ['private']);
    assert.deepEqual(w.app.db.all('SELECT id FROM items'), []);
    w.end();
  }
});

test('オンラインだけの画面で、重なった2つの書き込みが失敗したら、どちらも「書けなかった」と返す', async () => {
  const w = new World();
  const tab = await lanTabs(w, w.person('one'))();
  const g = await tab.create('notes', 'private');
  let second: Promise<void> | null = null;
  tab.onArrive = async () => {
    tab.onArrive = null;
    second = assert.rejects(tab.put(g, 'y', 'B'), { code: 'offline' }); // 1つ目を送っている間に書く
    for (let i = 0; i < 20; i++) await Promise.resolve();
    throw new Error('offline');
  };
  await assert.rejects(tab.put(g, 'x', 'A'), { code: 'offline' });
  await second!;
  assert.deepEqual([await tab.cloud.pendingCount(), await tab.view()], [0, {}]);
  w.end();
});

test('オンラインだけの画面で、同じ人が別のタブで登録し直したあとの書き込みは、届いたら成功を返す', async () => {
  const w = new World();
  const open = lanTabs(w, w.person('one'));
  const [tab1, tab2] = [await open(), await open()];
  const g = await tab1.create('notes', 'private');
  await tab2.register();
  await tab1.put(g, 'x', 'mine');
  await tab2.sync();
  assert.deepEqual(await tab2.view(), { [`${g}/x`]: 'mine' });
  w.end();
});

test('オンラインだけの画面で「送れなかった分」を送り直して失敗しても、中身は手元に残る', async () => {
  const w = new World();
  const one = w.person('one');
  const lan = await lanTabs(w, one)();
  const phone = await w.device(one);
  const g = await lan.create('notes', 'family');
  const saved = w.backup();
  await lan.share(g, 'private');
  await lan.put(g, 'x', 'mine');
  w.restore(saved);
  // 戻したサーバーでは「家族」のままで、「自分だけ」に戻す切り替えより新しい共有がある
  await phone.sync();
  w.now += 60_000;
  await phone.share(g, 'private');
  await phone.share(g, 'family');
  await phone.sync();
  await lan.sync();
  const [h] = await lan.cloud.held();
  assert.deepEqual([h!.data, h!.reason], ['mine', 'scope_changed']);
  lan.offline = true;
  let retry = async (): Promise<void> => undefined;
  await assert.rejects(lan.cloud.resendHeld(h!.k, 'family'), (e: NotSavedError) => {
    retry = e.retry;
    return e.code === 'offline';
  });
  await assert.rejects(lan.cloud.saveHeldAsNew(h!.k), { code: 'offline' });
  assert.deepEqual((await lan.cloud.held()).map((x) => x.data), ['mine']);
  lan.offline = false;
  await retry();
  assert.deepEqual([await lan.cloud.held(), await lan.view()], [[], { [`${g}/x`]: 'mine' }]);
  w.end();
});

test('2つのタブの返事が入れ替わって届き、その間の控えに戻しても、書いた件と消した件が失われず、消した件は家族に見えない', async () => {
  const w = new World();
  const one = w.person('one');
  const tab1 = await w.device(one);
  const mac = await w.device(one);
  const other = await w.device(w.person('two'));
  const g = await tab1.create('notes', 'private');
  await tab1.put(g, 's', 'SECRET');
  for (const d of [tab1, mac, other]) await d.sync();
  const tab2 = await tabOf(tab1);
  await mac.put(g, 'm', 'x');
  await mac.sync();

  let saved = '';
  let first: Promise<unknown> = Promise.resolve();
  let release = (): void => undefined;
  const held = new Promise<void>((r) => (release = r));
  tab2.afterReply = async () => {
    // tab2 の返事はもうできている。控えを取ってから、tab1 の変更が届く。tab1 の返事は、tab2 のあとまで待たせる
    tab2.afterReply = null;
    saved = w.backup();
    await tab1.remove(g, 's');
    await tab1.put(g, 'new', 'WRITTEN');
    await new Promise<void>((arrived) => {
      tab1.afterReply = async () => {
        tab1.afterReply = null;
        tab1.fault = () => 'drop_request';
        arrived();
        await held;
      };
      first = tab1.cloud.sync();
    });
  };
  await tab2.cloud.sync();
  release();
  await first;
  tab1.fault = () => 'none';

  w.restore(saved);
  w.now += 60_000;
  await tab1.reopen();
  await tab1.share(g, 'family');
  for (const d of [tab1, other, mac, tab1]) await d.sync();
  const want = { [`${g}/m`]: 'x', [`${g}/new`]: 'WRITTEN' };
  for (const d of [tab1, mac, other]) assert.deepEqual(await d.view(), want);
  assert.ok(!w.replies.some((r) => r.person === other.person && r.text.includes('SECRET')));
  w.end();
});

test('送信中に、別のタブの返事で同期の印が替わっても、sync が返ったら、書いた分は送り終わっている', async () => {
  const w = new World();
  const one = w.person('one');
  const tab1 = await w.device(one);
  const mac = await w.device(one);
  const g = await tab1.create('notes', 'private');
  for (const d of [tab1, mac]) await d.sync();
  const tab2 = await tabOf(tab1);
  await mac.put(g, 'm', 'x');
  await mac.sync();

  let release = (): void => undefined;
  const held = new Promise<void>((r) => (release = r));
  let ready = (): void => undefined;
  const replied = new Promise<void>((r) => (ready = r));
  tab2.afterReply = async () => {
    tab2.afterReply = null;
    ready();
    await held;
  };
  const second = tab2.cloud.sync(); // 書く前に出た同期。返事はできたが、まだ処理していない
  await replied;
  await tab1.put(g, 'x', 'mine');
  tab1.afterReply = async () => {
    tab1.afterReply = null;
    release();
    await second; // tab1 が返事を処理する前に、印が替わる
  };
  await tab1.sync();
  assert.equal(await tab1.cloud.pendingCount(), 0);
  assert.deepEqual(await tab1.view(), { [`${g}/m`]: 'x', [`${g}/x`]: 'mine' });
  w.end();
});

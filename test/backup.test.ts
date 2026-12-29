import assert from 'node:assert/strict';
import { chmodSync, cpSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import { DAY, Device, World } from './harness.ts';
import { Opener, rootOf } from './sealed.ts';
import { type BackupReport, PART, tool } from './testkit.ts';

const LONG = '長い中身'.repeat(9);
const opener = new Opener();
/** 控えの中のファイルを、別に書いた開け方で開ける */
const opened = (path: string, name: string, text: string): string => opener.open('file', Buffer.from(name, 'hex'), rootOf(Buffer.from(text), PART), PART, readFileSync(path)).toString();

interface Scene { w: World; to: string; one: Device; two: Device; g: string; ids: string[] }
/** 2人の端末と、件、ファイル、前の版、ゴミ箱、送りかけのあるサーバー */
async function scene(): Promise<Scene> {
  const w = new World();
  w.restore(w.backup());
  const [one, two] = [await w.device(w.person('one')), await w.device(w.person('two'))];
  const g = await one.create('notes', 'family');
  const ids: string[] = [];
  for (const [n, text] of ['い', LONG, ''].entries()) {
    const id = await one.cloud.addFile(g, new Blob([text]));
    ids.push(id);
    await one.cloud.write((x) => x.put(g, `f${n}`, `ファイル${n}`, [id]));
  }
  await all(one, two);
  await one.put(g, 'a', '1');
  await one.sync();
  await one.put(g, 'a', '2');
  await one.put(g, 'gone', 'x');
  await one.sync();
  await one.remove(g, 'gone');
  await all(one, two);
  return { w, to: join(w.dir, 'to'), one, two, g, ids };
}
async function all(...devices: Device[]): Promise<void> {
  for (let i = 0; i < 2; i++) {
    for (const d of devices) {
      await d.sync();
      assert.equal(await d.cloud.sendFiles(), 'ok');
    }
  }
}
const prepare = (to: string): void => void mkdirSync(to, { recursive: true });
const good = <T extends BackupReport>(r: T): T => {
  assert.deepEqual([r.ok, r.saved, r.error, r.broken, r.damaged], [true, true, null, 0, 0], JSON.stringify(r));
  return r;
};
/** データベースの中身。戻すと変わってよい、日付と世代は除く */
const contents = (path: string): Record<string, unknown[]> => {
  const db = new DatabaseSync(path, { readOnly: true });
  try {
    const out: Record<string, unknown[]> = {};
    for (const t of ['people', 'devices', 'groups', 'items', 'versions', 'uses', 'files', 'seen', 'secret']) {
      out[t] = (db.prepare(`SELECT * FROM ${t}`).all() as Record<string, unknown>[]).map(({ kept_at: _k, ...r }) => (t === 'files' ? { ...r, at: 0 } : { ...r }));
    }
    return out;
  } finally {
    db.close();
  }
};
/** 別の機械の、空のフォルダに戻し、一覧のとおりにそろっていることを見る */
function restoreElsewhere(w: World, to: string, name?: string): { path: string; files: string; data: Record<string, unknown[]> } {
  const dir = join(w.dir, `other-${Math.random()}`);
  mkdirSync(dir);
  const at = { path: join(dir, 'x.db'), files: join(dir, 'x.files'), to, now: w.now };
  const r = tool.restore(at, name === undefined ? {} : { name });
  assert.deepEqual([r.error, r.lacking], [null, 0]);
  const data = contents(at.path);
  const whole = (data['files'] as { name: string; size: number; done: number }[]).filter((f) => f.done === 1);
  for (const f of whole) assert.equal(statSync(join(at.files, 'whole', f.name)).size, f.size);
  assert.ok(r.files >= whole.length);
  return { ...at, data };
}

test('動いているサーバーの控えを取り、別の空のフォルダに戻すと、件、履歴、ゴミ箱、ファイルがそのまま使える', async () => {
  const { w, to, one, two, g, ids } = await scene();
  prepare(to);
  const first = good(tool.backup(w.places(to), { new: true }));
  assert.deepEqual([first.files, first.added], [3, 3]);
  const [view, trash] = [await one.view(), await one.cloud.trash()];
  // 控えの中に、別の仕組みの名前や、開きかけのものがない
  for (const name of [...readdirSync(to), ...readdirSync(join(to, 'files'))]) assert.match(name, /^[a-z0-9.-]+$/);
  assert.ok(!readdirSync(to).some((n) => n.endsWith('.part')));

  const at = restoreElsewhere(w, to);
  assert.deepEqual(at.data, contents(w.path));
  w.app.close();
  w.path = at.path;
  w.filesDir = at.files;
  w.now += DAY;
  w.reopen();
  await one.put(g, 'a', '3');
  await all(one, two);
  assert.deepEqual(await one.view(), { ...view, [`${g}/a`]: '3' });
  assert.deepEqual((await one.cloud.trash()).items.map((i) => i.data), trash.items.map((i) => i.data));
  const fresh = await w.device(two.person);
  await fresh.sync();
  assert.equal(await (await fresh.cloud.openFile(g, ids[1]!)).text(), LONG);
  w.end();
});

test('2回目からは、増えた分だけを写す。日ごとと週ごとに残し、使わなくなったファイルを消す', async () => {
  const { w, to, one, g, ids } = await scene();
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  assert.deepEqual([good(tool.backup(w.places(to))).added], [0]);
  await one.cloud.write((x) => x.remove(g, 'f1'));
  const extra = await one.cloud.addFile(g, new Blob(['あとから']));
  await one.cloud.write((x) => x.put(g, 'more', '足した', [extra]));
  await all(one);
  assert.equal(good(tool.backup(w.places(to))).added, 1);
  const names: string[] = [];
  for (let day = 0; day < 100; day++) {
    w.now += DAY;
    w.app.room.sweep();
    const r = good(tool.backup(w.places(to)));
    names.push(r.at);
    assert.ok(tool.list(w.places(to)).names.length <= 11);
  }
  assert.equal(tool.list(w.places(to)).names.length, 11);
  // 期限で消えたファイルは、使う世代がなくなったら、控えからも消える
  assert.equal(readdirSync(join(to, 'files')).length, 3);
  assert.ok(ids.length === 3);
  for (const name of tool.list(w.places(to)).names) assert.deepEqual({ ...tool.check(w.places(to), { name }), steps: 0 }, { error: null, name, newer: 0, later: null, files: 3, lacking: 0, badDb: false, bad: 0, unread: 0, badMark: false, steps: 0 });
  w.end();
});

test('写したあとで、ファイルを写す前に期限で消えても、その控えだけで戻せる。どの瞬間に消えても同じ', async () => {
  const { w, to, one, g } = await scene();
  await one.cloud.write((x) => x.remove(g, 'f1'));
  await all(one);
  w.now += 30 * DAY;
  w.app.room.sweep(); // ゴミ箱の版が消え、ファイルはここから30日
  w.now += 29 * DAY;
  const base = w.backup();
  const files = join(w.dir, 'kept');
  cpSync(join(w.dir, 'files'), files, { recursive: true, preserveTimestamps: true });
  let caught = 0;
  for (let at = 1, last = Infinity; at <= last; at++) {
    w.app.close();
    rmSync(to, { recursive: true, force: true });
    rmSync(join(w.dir, 'files'), { recursive: true });
    cpSync(files, join(w.dir, 'files'), { recursive: true, preserveTimestamps: true });
    const db = w.file();
    cpSync(base, db);
    w.path = db;
    w.reopen();
    assert.equal(readdirSync(join(w.dir, 'files/whole')).length, 3);
    prepare(to);
    const then = [{ at, header: w.app.header('sweep', { now: w.now + 2 * DAY }) }];
    const r = good(tool.backup(w.places(to), { new: true, then }));
    last = r.steps;
    assert.equal(readdirSync(join(w.dir, 'files/whole')).length, 2);
    if (r.files === 2) caught++;
    assert.equal(tool.check(w.places(to)).bad, 0);
    restoreElsewhere(w, to);
  }
  assert.ok(caught > 3, `${caught}`);
  w.end();
});

test('控えを取っている間に、書き込み、削除、共有の切り替え、再起動があっても、ある1つの時点の姿になる', async () => {
  const { w, to, one, two, g } = await scene();
  const row = (kind: string, more: object) => ({ kind, uid: `u${Math.random()}`.replace('.', ''), group: g, at: w.now, ...more });
  const call = (key: string, ...ops: object[]) => ({ header: w.app.header('call', { path: '/v1/sync', authorization: `Bearer ${key}` }), body: JSON.stringify({ token: null, tab: null, now: w.now, ops }) });
  const { path, files } = w.places(to);
  for (let at = 1, last = Infinity; at <= last; at += 3) {
    rmSync(to, { recursive: true, force: true });
    prepare(to);
    const then = [
      { at, ...call(two.key, row('put', { id: `n${at}`, data: '途中', scope: 'family', base: 0, baseVer: null })) },
      { at: at + 1, ...call(one.key, row('delete', { id: `n${at}`, base: 9e15, baseVer: null })) },
      { at: at + 1, ...call(one.key, row('share', { scope: 'private', base: 9e15, seen: null, shown: [], cancels: [] })) },
      { at: at + 2, header: w.app.header('open', { path, files, limit: 1e9, minFree: 0, part: 8 }) },
      { at: at + 3, ...call(one.key, row('share', { scope: 'family', base: 9e15, seen: null, shown: [] , cancels: [] })) },
    ];
    last = good(tool.backup(w.places(to), { new: true, then })).steps;
    restoreElsewhere(w, to);
  }
  w.end();
});

test('どこで止まっても、つなぎが切れても、前の控えはそのまま使え、次の回が続きから済ませる', async () => {
  const { w, to, one, g } = await scene();
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  const before = restoreElsewhere(w, to).data;
  const kept = join(w.dir, 'kept');
  cpSync(to, kept, { recursive: true });
  const extra = await one.cloud.addFile(g, new Blob([`${LONG}${LONG}`]));
  await one.cloud.write((x) => x.put(g, 'f1', '入れ替えた', [extra]));
  await all(one);
  w.now += 1000;
  const after = contents(w.path);
  for (const onlyTo of [false, true]) {
    for (let die = 1; ; die++) {
      rmSync(to, { recursive: true });
      cpSync(kept, to, { recursive: true });
      const r = tool.backup(w.places(to), { die, onlyTo });
      if (r.error === null && r.steps < die) break;
      const [newest] = tool.list(w.places(to)).names;
      // 一覧まで書けていれば、新しい控え。そうでなければ、前の控え
      assert.deepEqual(restoreElsewhere(w, to, newest).data, r.saved || tool.list(w.places(to)).names.length > 1 ? after : before, `${die}`);
      const again = good(tool.backup(w.places(to)));
      assert.ok(again.addedBytes <= 216);
      assert.deepEqual(restoreElsewhere(w, to).data, after);
      assert.ok(!readdirSync(to).some((n) => n.endsWith('.part')) && !readdirSync(join(to, 'files')).some((n) => n.endsWith('.part')), `${die}`);
    }
  }
  w.end();
});

test('はじめての控えも、どこで止まっても続きから取れる。印のない場所や、別のサーバーの控えがある場所には書かない', async () => {
  const { w, to } = await scene();
  assert.equal(tool.backup(w.places(to), { new: true }).error, 'backup:NotFound', 'フォルダがなければ作らない');
  prepare(to);
  assert.equal(tool.backup(w.places(to)).error, 'not_prepared');
  assert.deepEqual(readdirSync(to), []);
  for (let die = 1; ; die++) {
    rmSync(to, { recursive: true });
    prepare(to);
    const r = tool.backup(w.places(to), { new: true, die });
    if (r.error === null && r.steps < die) break;
    good(tool.backup(w.places(to), { new: true }));
    restoreElsewhere(w, to);
  }
  const names = readdirSync(to);
  w.rebuild();
  assert.equal(tool.backup(w.places(to), { new: true }).error, 'other_server');
  assert.deepEqual(readdirSync(to), names);
  w.end();
});

test('書いたのに中身が違えば気づき、良い控えに数えない', async () => {
  const { w, to } = await scene();
  let noticed = 0;
  for (let flip = 1; flip <= 45; flip++) {
    rmSync(to, { recursive: true, force: true });
    prepare(to);
    const r = tool.backup(w.places(to), { new: true, flip });
    if (r.error === null) continue; // 空のファイルか、書き終えたあと
    noticed++;
    assert.deepEqual([r.ok, r.saved, r.error], [false, false, 'backup:InvalidData']);
    assert.deepEqual(tool.list(w.places(to)).names, []);
    good(tool.backup(w.places(to), { new: true }));
    restoreElsewhere(w, to);
  }
  assert.ok(noticed > 10, `${noticed}`);
  w.end();
});

test('前からあるファイルを順に読み直し、壊れていれば取り直す。サーバーの側が壊れていたら、控えのほうを残して知らせる', async () => {
  const { w, to, ids } = await scene();
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  const [big] = w.app.db.all<{ name: string }>('SELECT name FROM files WHERE id = ?', ids[1]!);
  const [here, there] = [join(w.dir, 'files/whole', big!.name), join(to, 'files', opener.name(big!.name))];
  const spoil = (path: string): void => {
    const bytes = readFileSync(path);
    bytes[bytes.length - 1]! ^= 1;
    writeFileSync(path, bytes);
  };
  const some = (n = 6): BackupReport[] => Array.from({ length: n }, () => ((w.now += 1000), tool.backup(w.places(to), { days: 99 })));

  spoil(there);
  const fixed = some();
  assert.deepEqual([fixed.filter((r) => r.repaired === 1).length, fixed.every((r) => r.ok)], [1, true]);
  assert.equal(opened(there, big!.name, LONG), LONG);
  // 控えからなくなっていても同じ
  rmSync(there);
  assert.equal(good(some(1)[0]!).added, 1);

  spoil(here);
  const lastGood = w.now;
  const found = some();
  const bad = found.filter((r) => !r.ok);
  assert.ok(bad.length >= 1 && bad.every((r) => r.saved && r.broken === 1), JSON.stringify(found));
  assert.ok(bad.every((r) => Date.parse(r.lastOk!) >= lastGood && r.lastOk !== r.at));
  assert.equal(opened(there, big!.name, LONG), LONG);
  restoreElsewhere(w, to);
  // サーバーの側にしかなく、それが壊れていたら、控えには入れない
  rmSync(there);
  const [lacking] = some(1);
  assert.deepEqual([lacking!.ok, lacking!.saved, lacking!.broken, lacking!.files], [false, true, 1, 2]);
  assert.ok(!existsSync(there));
  rmSync(here);
  assert.deepEqual(some(1).map((r) => [r.ok, r.saved, r.broken, r.files]), [[false, true, 1, 2]]);
  w.end();
});

test('サーバーの側のファイルが読めないだけのときは、壊れているともなくなったとも言わず、読めるようになったら控えに入れる', async () => {
  const { w, to } = await scene();
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  const places = w.places(to);
  const names = readdirSync(join(places.files, 'whole')).map((name) => join(places.files, 'whole', name));
  const big = names.find((path) => statSync(path).size > 40)!;
  const some = (n: number): BackupReport[] => Array.from({ length: n }, () => ((w.now += 1000), tool.backup(places, { days: 99 })));
  const seen = (r: BackupReport): unknown[] => [r.ok, r.saved, r.broken, r.damaged, r.unread, r.files];

  // 控えに良いものがある。順に読み直す回だけが気づく
  chmodSync(big, 0);
  const found = some(6).filter((r) => !r.ok);
  assert.ok(found.length >= 1);
  for (const r of found) assert.deepEqual(seen(r), [false, true, 0, 0, 1, 3]);
  // 控えにない
  rmSync(join(to, 'files'), { recursive: true });
  assert.deepEqual(some(1).map(seen), [[false, true, 0, 0, 1, 2]]);
  chmodSync(big, 0o600);
  const [r] = some(1);
  assert.deepEqual([r!.saved, r!.broken, r!.unread, r!.files, r!.added], [true, 0, 0, 3, 1]);

  // 記録のないファイル（控えから戻したあと）は、読んでハッシュを決める
  const stray = join(places.files, 'whole', 'c'.repeat(32));
  writeFileSync(stray, LONG, { mode: 0 });
  w.app.db.run('INSERT INTO strays VALUES (?, 1, ?, ?, 0)', 'c'.repeat(32), statSync(stray).size, w.now + DAY);
  assert.deepEqual(some(1).map(seen), [[false, true, 0, 0, 1, 3]]);
  chmodSync(stray, 0o600);
  assert.deepEqual(some(1).map(seen), [[true, true, 0, 0, 0, 4]]);
  // 本当に短いものと、ないものは、いままでどおり
  writeFileSync(stray, LONG.slice(1));
  rmSync(join(to, 'files'), { recursive: true });
  assert.deepEqual(some(1).map((r) => [r.broken, r.unread, r.files]), [[1, 0, 3]]);
  w.end();
});

test('控えの側が壊れていて取り直せなかったファイルは、次の回からはじめに読み直す。取り直せるまで、控えに載せず、成功にもしない', async () => {
  const { w, to, ids } = await scene();
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  const places = w.places(to);
  const file = (id: string): { here: string; there: string; name: string } => {
    const [{ name }] = w.app.db.all<{ name: string }>('SELECT name FROM files WHERE id = ?', id) as [{ name: string }];
    return { here: join(places.files, 'whole', name), there: join(to, 'files', opener.name(name)), name };
  };
  const [small, big] = [file(ids[0]!), file(ids[1]!)];
  const spoil = (path: string): void => {
    const bytes = readFileSync(path);
    bytes[bytes.length - 1]! ^= 1;
    writeFileSync(path, bytes);
  };
  const take = (more: Parameters<typeof tool.backup>[1] = {}): BackupReport => ((w.now += 1000), tool.backup(places, { days: 99, ...more }));
  const seen = (r: BackupReport): unknown[] => [r.ok, r.saved, r.damaged, r.unread, r.repaired, r.files];
  const bad = (): number => tool.check({ ...places, now: w.now }).bad;

  // 控えの側が壊れ、サーバーの側は読めない
  spoil(big.there);
  chmodSync(big.here, 0);
  let found = take();
  for (let i = 0; found.damaged === 0 && i < 6; i++) found = take();
  assert.deepEqual(seen(found), [false, true, 1, 1, 0, 2]);
  // 順番が先へ進んでも、毎回はじめに読み直す。壊れたものを載せた控えは、できない
  for (let i = 0; i < 6; i++) assert.deepEqual([seen(take()), bad()], [[false, true, 1, 1, 0, 2], 0]);
  // 控えの側もたまたま読めない回は、確認できるまで載せない
  const blind = take({ lies: [{ end: opener.name(big.name), blind: true }] });
  assert.deepEqual([blind.ok, blind.saved, blind.files], [false, true, 2]);
  assert.deepEqual(seen(take()), [false, true, 1, 1, 0, 2]);
  // 取り直せないものがあっても、ほかのファイルの読み直しは進む
  spoil(small.there);
  assert.equal(Array.from({ length: 6 }, () => take()).filter((r) => r.repaired === 1).length, 1);
  assert.equal(opened(small.there, small.name, 'い'), 'い');
  // 読めるようになった回に取り直す
  chmodSync(big.here, 0o600);
  assert.deepEqual([seen(take()), bad()], [[true, true, 0, 0, 1, 3], 0]);
  assert.equal(opened(big.there, big.name, LONG), LONG);
  w.end();
});

test('サーバーのデータベースが壊れていたら、控えを作らずに失敗にする', async () => {
  const { w, to } = await scene();
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  w.app.close();
  const bytes = readFileSync(w.path);
  bytes.fill(0xaa, bytes.length - 6000, bytes.length - 100);
  const broken = w.file();
  writeFileSync(broken, bytes);
  const r = tool.backup({ ...w.places(to), path: broken });
  assert.equal(r.saved, false);
  assert.match(r.error!, /^(database|sqlite)/);
  assert.equal(tool.list(w.places(to)).names.length, 1);
  w.reopen();
  w.end();
});

test('一覧や写しが壊れた世代は、数えずに知らせる。見つけた回は何も消さず、次の回で片づける', async () => {
  for (const end of ['.list', '.db']) {
    const { w, to } = await scene();
    prepare(to);
    for (let i = 0; i < 3; i++) {
      good(tool.backup(w.places(to), { new: true, days: 99 }));
      w.now += DAY;
    }
    const target = tool.list(w.places(to)).names[1]!;
    const bytes = readFileSync(join(to, target + end));
    bytes[bytes.length >> 1]! ^= 1;
    writeFileSync(join(to, target + end), bytes);
    if (end === '.list') assert.deepEqual([tool.list(w.places(to)).damaged, tool.list(w.places(to)).names.length], [1, 2]);
    else assert.equal(tool.check(w.places(to), { name: target }).badDb, true);
    // 写しは、毎回2つずつ、順に見る
    let r: BackupReport;
    for (let i = 0; (r = tool.backup(w.places(to), { days: 99 })).ok; i++) {
      w.now += DAY;
      assert.ok(i < 9);
    }
    assert.deepEqual([r.saved, r.damaged, r.dropped], [true, 1, 0]);
    assert.ok(existsSync(join(to, `${target}.db`)));
    w.now += DAY;
    good(tool.backup(w.places(to), { days: 99 }));
    assert.ok(!readdirSync(to).some((n) => n.startsWith(target)));
    w.end();
  }
});

test('上限か空きを超えそうなら、古い世代から消す。新しい2つは消さず、入らなければ何も消さない', async () => {
  const { w, to } = await scene();
  prepare(to);
  // 大きさは、ほとんどデータベースの写しで決まる
  const { total: single } = good(tool.backup(w.places(to), { new: true }));
  for (let i = 0; i < 4; i++) {
    w.now += DAY;
    good(tool.backup(w.places(to)));
  }
  assert.equal(tool.list(w.places(to)).names.length, 5);
  w.now += DAY;
  // 3つ分と少し：新しい2つを残し、古い3つを消して入れる
  const r = good(tool.backup(w.places(to), { limit: Math.ceil(single * 3.2) }));
  assert.deepEqual([r.dropped, tool.list(w.places(to)).names.length], [3, 3]);
  const names = readdirSync(to).sort();
  w.now += DAY;
  const full = tool.backup(w.places(to), { limit: Math.ceil(single * 2.5) });
  assert.deepEqual([full.error, full.saved, full.dropped], ['full', false, 0]);
  assert.deepEqual(readdirSync(to).sort(), names);
  // 書いている途中で、いっぱいになった
  for (const room of [0, 10, 5000]) {
    assert.equal(tool.backup(w.places(to), { room }).error, 'backup:StorageFull');
    assert.equal(tool.list(w.places(to)).names.length, 3);
    restoreElsewhere(w, to);
  }
  good(tool.backup(w.places(to)));
  w.end();
});

test('戻すのを、どこで強制終了しても、「前のまま」か「戻し終わり」になり、やり直せる', async () => {
  const { w, to, one, g } = await scene();
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  const [saved] = tool.list(w.places(to)).names;
  const old = contents(w.path);
  const extra = await one.cloud.addFile(g, new Blob(['控えのあとのファイル']));
  await one.cloud.write((x) => x.put(g, 'f0', '控えのあと', [extra]));
  await all(one);
  // 動いていたサーバーを強制終了したのと同じく、-wal を残す
  const now = contents(w.path);
  const kept = join(w.dir, 'kept');
  mkdirSync(kept);
  for (const more of ['', '-wal', '-shm']) cpSync(w.path + more, join(kept, `x.db${more}`));
  cpSync(join(w.dir, 'files'), join(kept, 'x.files'), { recursive: true });
  const data = join(w.dir, 'data');
  const at = { path: join(data, 'x.db'), files: join(data, 'x.files'), to, now: w.now };
  const names = readdirSync(join(kept, 'x.files/whole')).sort();
  let [before, after] = [0, 0];
  for (let die = 1; ; die++) {
    rmSync(data, { recursive: true, force: true });
    cpSync(kept, data, { recursive: true });
    const r = tool.restore(at, { die, name: saved! });
    if (r.error === null && r.steps < die) break;
    // 次に動かすコマンドが、はじめに続きをする
    assert.equal(tool.finish(at).error, null);
    const found = contents(at.path);
    if (JSON.stringify(found) === JSON.stringify(now)) {
      before++;
      assert.deepEqual(readdirSync(join(data, 'x.files/whole')).filter((n) => !n.endsWith('.part')).sort(), names);
      assert.deepEqual(tool.restore(at).error, null);
    } else after++;
    assert.deepEqual(contents(at.path), old, `${die}`);
    const aside = readdirSync(data).find((n) => /^x\.db\.before-[0-9-]+$/.test(n))!;
    assert.deepEqual(contents(join(data, aside)), now, 'よけたデータ');
    const files = readdirSync(join(data, 'x.files')).filter((n) => n.startsWith('before-'));
    assert.ok(files.some((n) => JSON.stringify(readdirSync(join(data, 'x.files', n)).sort()) === JSON.stringify(names)));
  }
  assert.ok(before > 10 && after >= 5, `${before} ${after}`);
  w.end();
});

test('控えの側が壊れていたら、戻さない。サーバーに良いものが残っていれば、それを使う。中身なしで戻すこともできる', async () => {
  const { w, to, ids } = await scene();
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  const [big] = w.app.db.all<{ name: string }>('SELECT name FROM files WHERE id = ?', ids[1]!);
  const there = join(to, 'files', opener.name(big!.name));
  const spoiled = readFileSync(there);
  spoiled[100]! ^= 1;
  writeFileSync(there, spoiled);
  assert.equal(tool.check(w.places(to)).bad, 1);
  const elsewhere = { path: join(w.dir, 'e/x.db'), files: join(w.dir, 'e/x.files'), to, now: w.now };
  mkdirSync(join(w.dir, 'e'));
  assert.equal(tool.restore(elsewhere).error, 'damaged_files');
  assert.ok(!existsSync(elsewhere.path));
  w.app.close();
  assert.deepEqual([tool.restore(w.places(to)).error], [null]);
  const r = tool.restore(elsewhere, { lacking: true });
  assert.deepEqual([r.error, r.files, r.lacking], [null, 3, 1]);
  const [name] = tool.list(w.places(to)).names;
  writeFileSync(join(to, `${name}.db`), Buffer.alloc(statSync(join(to, `${name}.db`)).size));
  assert.equal(tool.restore(elsewhere).error, 'damaged_database');
  assert.equal(tool.restore(elsewhere, { name: '20000101-000000' }).error, 'no_backup');
  w.reopen();
  w.end();
});

test('30日より古い控えに戻しても、起動したとたんに何も消えず、30日の間に端末が送り直せる', async () => {
  const { w, to, one, two, g } = await scene();
  await one.cloud.write((x) => x.remove(g, 'f1'));
  await all(one, two);
  prepare(to);
  w.now += 29 * DAY; // もうすぐ期限
  good(tool.backup(w.places(to), { new: true }));
  const view = await two.view();
  const counts = (): unknown => w.app.db.get('SELECT (SELECT count(*) FROM versions) AS v, (SELECT count(*) FROM files) AS f, (SELECT count(*) FROM uses) AS u');
  const before = counts();
  w.now += 100 * DAY;
  w.app.room.sweep();
  assert.notDeepEqual(counts(), before);
  w.app.close();
  assert.equal(tool.restore(w.places(to)).error, null);
  w.reopen();
  assert.deepEqual(counts(), before);
  w.now += 29 * DAY;
  w.app.room.sweep();
  assert.deepEqual(counts(), before);
  await all(one, two);
  assert.deepEqual(await two.view(), view);
  assert.equal((await one.cloud.trash()).items.length, 2);
  w.end();
});

test('時計が遅れた機械に戻しても、端末の送り直しは断られず、控えのあとに書いたものが消えない', async () => {
  // 控えより前、控えと失われた時点の間、の時計
  for (const back of [-400 * DAY, -1000, 5 * DAY]) {
    const { w, to, one, two, g } = await scene();
    const closed = await one.create('notes', 'family');
    await one.put(closed, 'a', 'あとで隠す');
    await all(one, two);
    prepare(to);
    good(tool.backup(w.places(to), { new: true }));
    const saved = w.now;
    w.now += 10 * DAY;
    w.restore(w.backup()); // 控えのあとに再起動しているので、番号も進んでいる
    await two.put(g, 'a', '控えのあと');
    await two.put(g, 'new', '新しい');
    await one.share(closed, 'private');
    await all(two, one);
    const view = await one.view();
    w.app.close();
    w.now = saved + back;
    assert.equal(tool.restore(w.places(to)).error, null);
    w.reopen();
    // 印が失われていない端末が、先に書く
    const third = await w.device(one.person);
    await third.sync();
    await third.put(g, 'third', '戻したあと');
    await third.sync();
    await all(one, two, third);
    assert.deepEqual(await two.cloud.held(), []);
    assert.deepEqual(await two.groups(), [g], '控えのあとに「自分だけ」に戻した');
    assert.deepEqual(await one.view(), { ...view, [`${g}/third`]: '戻したあと' }, `${back}`);
    // もう一度戻しても同じ
    w.now += 1000;
    w.app.close();
    assert.equal(tool.restore(w.places(to)).error, null);
    w.reopen();
    if ((await third.cloud.sync()) === 'unregistered') await third.register();
    await all(two, third, one);
    assert.deepEqual(await one.view(), { ...view, [`${g}/third`]: '戻したあと' }, `${back}（2回目）`);
    w.end();
  }
});

test('時計が遅れた機械で同じ控えに2回戻しても、1回目のあとに配った番号と重ならず、書いたものが消えない', async () => {
  for (const writes of [1, 40]) {
    const { w, to, one, two, g } = await scene();
    const mac = await w.device(one.person);
    await all(one, two, mac);
    prepare(to);
    good(tool.backup(w.places(to), { new: true }));
    const restore = () => {
      w.app.close();
      w.now -= DAY;
      assert.equal(tool.restore(w.places(to)).error, null);
      w.reopen();
    };
    restore();
    await mac.sync();
    // mac が知らない番号を、one が持っている
    for (let i = 0; i < 20; i++) await one.put(g, `n${i}`, i);
    await one.sync();
    await one.put(g, 'a', '1回目のあと');
    await one.sync();
    restore();
    // 番号が進んでから、one がつなぐ
    for (let i = 0; i < writes; i++) {
      await mac.put(g, `m${i}`, i);
      await mac.sync();
    }
    await all(one, mac);
    const view = await mac.view();
    assert.equal(view[`${g}/a`], '1回目のあと');
    assert.equal(Object.keys(view).filter((k) => /\/[nm]\d+$/.test(k)).length, 20 + writes);
    assert.deepEqual(await one.view(), view);
    w.end();
  }
});

test('送りかけのファイルがある控えに、続けて戻しても、届いていない部分を、届いたことにしない', async () => {
  const w = new World();
  w.restore(w.backup());
  const one = await w.device(w.person('one'));
  const g = await one.create('notes', 'private');
  await one.sync();
  const text = '0123456789'.repeat(5);
  const id = await one.cloud.addFile(g, new Blob([text]));
  await one.cloud.write((x) => x.put(g, 'a', 'x', [id]));
  /** n 個の部分を送ったところで、切れる */
  const sendSome = async (n: number) => {
    let left = n;
    const { send } = one.files;
    one.files.send = (...a) => (left-- > 0 ? send(...a) : Promise.reject(new Error('offline')));
    assert.equal(await one.cloud.sendFiles(), 'offline');
    one.files.send = send;
  };
  await sendSome(4);
  const to = join(w.dir, 'to');
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  const restore = () => {
    w.app.close();
    assert.equal(tool.restore(w.places(to)).error, null);
    w.reopen();
  };
  // 別の機械に戻し、はじめから少し送ったところで、もう一度戻す
  w.filesDir = join(w.dir, 'elsewhere');
  restore();
  await one.sync();
  await sendSome(1);
  restore();
  await one.sync();
  assert.equal(await one.cloud.sendFiles(), 'ok');
  await one.sync();
  const mac = await w.device(one.person);
  await mac.sync();
  assert.equal(await (await mac.cloud.openFile(g, id)).text(), text);
  w.end();
});

test('控えの置き場所が、いつ読めなくなっても、違う中身を返しても、途中で切れても、戻せる世代が残り、無事な世代は消えない', async () => {
  const { w, to } = await scene();
  prepare(to);
  const kept = join(w.dir, 'kept');
  const names: string[] = [];
  /** 前からある世代を全部読んで、使えるものを返す */
  const usable = (): string[] => tool.list(w.places(to)).names.filter((name) => {
    const c = tool.check(w.places(to), { name });
    return c.error === null && !c.badDb && c.bad === 0;
  });
  for (let i = 0; i < 3; i++) {
    good(tool.backup(w.places(to), { new: true }));
    w.now += DAY;
  }
  names.push(...tool.list(w.places(to)).names);
  assert.equal(names.length, 3);
  cpSync(to, kept, { recursive: true });
  const { steps } = tool.backup(w.places(to));
  let [cases, unread] = [0, 0];
  const run = (what: object, once = false): void => {
    cases++;
    rmSync(to, { recursive: true });
    cpSync(kept, to, { recursive: true });
    const r = tool.backup(w.places(to), what);
    const at = JSON.stringify([what, r]);
    assert.ok(usable().length >= 1, `戻せる世代がない ${at}`);
    // 新しい世代は使える。前の世代も、1度の読み違えでは外れない
    if (r.saved) assert.ok(usable().length >= (once ? 4 : 1), at);
    if (r.unread > 0) unread++;
    if (r.unread + r.damaged > 0) assert.equal(r.ok, false, at);
    // 読めるようになれば、どれも元どおり
    for (let i = 0; i < 2; i++) {
      w.now += 1000;
      tool.backup(w.places(to));
    }
    w.now -= 2000;
    const left = usable();
    for (const name of names) assert.ok(left.includes(name), `無事な ${name} が消えた ${at}`);
    w.now += 3000;
    good(tool.backup(w.places(to)));
    w.now -= 3000;
  };
  for (const blind of [true, false]) {
    // 1回だけ、しばらくの間、そこから先はずっと
    for (let from = 1; from <= steps; from++) for (const more of [0, 5, 999]) run({ lies: [{ from, to: from + more, blind }] }, more === 0);
    // その種類のものは、どれも。途中で切れる
    for (const end of ['.db', '.list']) for (let die = 1; die <= steps + 10; die++) run({ lies: [{ end, blind }], die, onlyTo: true });
  }
  assert.ok(unread > 50 && cases > 500, `${unread} ${cases}`);
  w.end();
});

test('壊れた世代を外すのは、新しい世代ができたあと。本当に壊れていれば、もう一度読んでから消す', async () => {
  for (const end of ['.list', '.db']) {
    const { w, to } = await scene();
    prepare(to);
    good(tool.backup(w.places(to), { new: true }));
    w.now += DAY;
    good(tool.backup(w.places(to)));
    const [target, other] = tool.list(w.places(to)).names as [string, string];
    const bytes = readFileSync(join(to, target + end));
    bytes[bytes.length >> 1]! ^= 1;
    writeFileSync(join(to, target + end), bytes);
    const kept = join(w.dir, 'kept');
    cpSync(to, kept, { recursive: true });
    w.now += DAY;
    for (let die = 1; ; die++) {
      rmSync(to, { recursive: true });
      cpSync(kept, to, { recursive: true });
      const r = tool.backup(w.places(to), { die });
      const { names } = tool.list(w.places(to));
      assert.ok(names.includes(other));
      if (existsSync(join(to, `${target}.bad`))) assert.ok(names.length >= 2, `新しい世代より先に外した ${die}`);
      if (r.error === null && r.steps < die) break;
    }
    // 外した世代の写しが、読めない間は消さない
    w.now += 1000;
    const r = tool.backup(w.places(to), { lies: [{ end: '.bad', blind: true }] });
    assert.deepEqual([r.ok, r.saved, r.unread, r.damaged, r.dropped], [false, true, 1, 0, 0]);
    assert.ok(existsSync(join(to, `${target}.bad`)));
    w.now += 1000;
    good(tool.backup(w.places(to)));
    assert.ok(!readdirSync(to).some((n) => n.startsWith(target)));
    w.end();
  }
});

test('上限に近いときも、残す新しい2つが本当に戻せると確認してから、古い世代を消す', async () => {
  for (const what of ['中身が違う', '読めない'] as const) {
    const { w, to } = await scene();
    prepare(to);
    const { total: single } = good(tool.backup(w.places(to), { new: true }));
    for (let i = 0; i < 3; i++) {
      w.now += DAY;
      good(tool.backup(w.places(to)));
    }
    w.now += DAY;
    const { names } = tool.list(w.places(to));
    const files = readdirSync(to);
    const lies = [{ end: '.db', blind: what === '読めない' }];
    const r = tool.backup(w.places(to), { limit: Math.ceil(single * 3.2), lies });
    assert.deepEqual([r.ok, r.saved, r.error, r.dropped], [false, false, 'full', 0], what);
    assert.ok(what === '読めない' ? r.unread > 0 : r.damaged > 0);
    assert.deepEqual([tool.list(w.places(to)).names, readdirSync(to)], [names, files]);
    good(tool.backup(w.places(to), { limit: Math.ceil(single * 3.2) }));
    w.end();
  }
});

test('時計が進んでいたときの控えがあっても、そのあとの新しい控えが壊れているか読めなければ、そう伝える', async () => {
  const { w, to } = await scene();
  prepare(to);
  w.now += 40 * DAY;
  tool.backup(w.places(to), { new: true });
  w.now -= 40 * DAY;
  tool.backup(w.places(to));
  const [newest, ahead] = tool.list(w.places(to)).names as [string, string];
  assert.ok(newest < ahead);
  mkdirSync(join(w.dir, 'e'));
  const elsewhere = { path: join(w.dir, 'e/x.db'), files: join(w.dir, 'e/x.files'), to, now: w.now };
  const lies = [{ end: `${newest}.list`, blind: true }];
  assert.deepEqual([tool.check(w.places(to), { lies }).name, tool.check(w.places(to), { lies }).newer], [ahead, 1]);
  writeFileSync(join(to, `${newest}.list`), 'x');
  assert.deepEqual([tool.check(w.places(to)).name, tool.check(w.places(to)).newer], [ahead, 1]);
  assert.equal(tool.check(w.places(to), { name: ahead }).newer, 0);
  const r = tool.restore(elsewhere);
  assert.deepEqual([r.error, r.name, r.newer], [null, ahead, 1]);
  w.end();
});

test('一番新しい控えが壊れているか読めなくて、前のものを使うときは、そう伝える。欠けている数も出す', async () => {
  const { w, to, ids } = await scene();
  prepare(to);
  good(tool.backup(w.places(to), { new: true }));
  w.now += DAY;
  good(tool.backup(w.places(to)));
  const [newest, before] = tool.list(w.places(to)).names as [string, string];
  const list = readFileSync(join(to, `${newest}.list`));
  assert.deepEqual([tool.check(w.places(to)).name, tool.check(w.places(to)).newer], [newest, 0]);
  const spoiled = Buffer.from(list);
  spoiled[20]! ^= 1;
  writeFileSync(join(to, `${newest}.list`), spoiled);
  assert.deepEqual([tool.check(w.places(to)).name, tool.check(w.places(to)).newer], [before, 1]);
  assert.equal(tool.check(w.places(to), { name: before }).newer, 0, '時点を選んだのなら、言わない');
  const elsewhere = (n: number) => {
    mkdirSync(join(w.dir, `e${n}`));
    return { path: join(w.dir, `e${n}/x.db`), files: join(w.dir, `e${n}/x.files`), to, now: w.now };
  };
  const r = tool.restore(elsewhere(1));
  assert.deepEqual([r.error, r.name, r.newer], [null, before, 1]);
  writeFileSync(join(to, `${newest}.list`), list);
  // 読めないだけのときも同じ。壊れているとは言わない
  const hidden = tool.check(w.places(to), { lies: [{ end: `${newest}.list`, blind: true }] });
  assert.deepEqual([hidden.name, hidden.newer], [before, 1]);
  const db = tool.check(w.places(to), { lies: [{ end: '.db', blind: true }] });
  assert.deepEqual([db.name, db.badDb, db.unread], [newest, false, 1]);
  assert.equal(tool.restore(elsewhere(2), { lies: [{ end: '.db', blind: true }] }).error, 'unread');
  assert.equal(tool.restore(elsewhere(3), { lies: [{ from: 1, end: '', blind: true }], name: newest }).error, 'unread');

  // 控えを取ったときに、サーバーの側で中身がなかった
  const [big] = w.app.db.all<{ name: string }>('SELECT name FROM files WHERE id = ?', ids[1]!);
  rmSync(join(w.dir, 'files/whole', big!.name));
  rmSync(join(to, 'files', opener.name(big!.name)));
  w.now += DAY;
  const lacking = tool.backup(w.places(to));
  assert.deepEqual([lacking.ok, lacking.saved, lacking.broken, lacking.files], [false, true, 1, 2]);
  const c = tool.check(w.places(to));
  assert.deepEqual([c.files, c.bad, c.lacking], [2, 0, 1]);
  const back = tool.restore(elsewhere(4));
  assert.deepEqual([back.error, back.files, back.lacking], [null, 3, 1]);
  w.end();
});

test('残す数を 0 にしても、一番新しい完成した2つは残る', async () => {
  const { w, to } = await scene();
  prepare(to);
  for (let i = 0; i < 4; i++) {
    good(tool.backup(w.places(to), { new: true, days: 0, weeks: 0 }));
    w.now += 60_000;
    assert.equal(tool.list(w.places(to)).names.length, Math.min(i + 1, 2));
    restoreElsewhere(w, to);
  }
  w.end();
});

test('時計が1度おかしくなっても、日ごとと週ごとの控えは残り、結果でおかしいと伝える', async () => {
  for (const wrong of [400 * DAY, -400 * DAY]) {
    const { w, to } = await scene();
    prepare(to);
    for (let i = 0; i < 5; i++) {
      good(tool.backup(w.places(to), { new: true }));
      w.now += DAY;
    }
    w.now += wrong;
    const odd = good(tool.backup(w.places(to)));
    assert.equal(odd.clock, wrong < 0, '前の控えより1日以上前なら、すぐに分かる');
    w.now -= wrong;
    const days: string[] = [];
    for (let i = 0; i < 12; i++) {
      w.now += DAY;
      const r = good(tool.backup(w.places(to)));
      if (i === 0) assert.equal(r.clock, wrong > 0);
      days.push(r.at.slice(0, 10).replaceAll('-', ''));
    }
    const { names } = tool.list(w.places(to));
    assert.deepEqual(names.slice(0, 7).map((n) => n.slice(0, 8)), days.reverse().slice(0, 7), '並びは取った順で、名前は取った日時');
    assert.ok(names.length > 7, `${names.join()}`);
    w.end();
  }
});

test('消した件に、書き直す前の版が生き返ったあと、消す前の控えに戻すと、控えの版がいまの版になり、生き返った版はファイルごと履歴から戻せる', async () => {
  const w = new World();
  w.restore(w.backup());
  const [first, to] = [join(w.dir, 'first'), join(w.dir, 'to')];
  mkdirSync(first);
  mkdirSync(to);
  const p = w.person('one');
  const [phone, old] = [await w.device(p), await w.device(p)];
  const back = (at: string) => { const places = w.places(at); w.app.close(); assert.equal(tool.restore(places).error, null); w.reopen(); };
  const g = await phone.create('notes', 'private');
  await all(phone);
  assert.ok(tool.backup(w.places(first), { new: true }).ok);
  const id = await phone.cloud.addFile(g, new Blob(['Aのファイル']));
  await phone.cloud.write((x) => x.put(g, 'a', 'A', [id]));
  await all(phone, old);
  const born = () => w.app.db.get<{ data: string; born: number }>('SELECT data, born FROM items');
  const made = born();
  await phone.put(g, 'a', 'B');
  await all(phone);
  back(first); // 履歴の A が失われ、phone から B だけが戻る
  await all(phone);
  assert.ok(tool.backup(w.places(to), { new: true }).ok);
  await phone.remove(g, 'a');
  await all(phone);
  await all(old, phone);
  assert.deepEqual([await phone.view('notes'), await old.view('notes')], [{ [`${g}/a`]: 'A' }, { [`${g}/a`]: 'A' }]);
  assert.deepEqual(born(), made, '生き返っても、いまの版になったときの番号は変わらない');
  back(to);
  await all(old, phone, old);
  assert.deepEqual([await phone.view('notes'), await old.view('notes')], [{ [`${g}/a`]: 'B' }, { [`${g}/a`]: 'B' }]);
  const { versions } = await phone.cloud.history(g, 'a');
  assert.deepEqual(versions.map((v) => [v.data, v.lost, v.files?.map((f) => [f.id, f.missing])]), [['A', true, [[id, false]]]]);
  await phone.cloud.restore(versions[0]!, 'private');
  await all(phone, old);
  assert.deepEqual(await old.view('notes'), { [`${g}/a`]: 'A' });
  assert.equal(await (await old.cloud.openFile(g, id)).text(), 'Aのファイル');
  w.end();
});

import assert from 'node:assert/strict';
import { cpSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import { DAY, Device, World } from './harness.ts';
import { type BackupReport, tool } from './testkit.ts';

const LONG = '長い中身'.repeat(9);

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
  for (const name of tool.list(w.places(to)).names) assert.deepEqual({ ...tool.check(w.places(to), { name }), steps: 0 }, { error: null, name, files: 3, badDb: false, bad: 0, steps: 0 });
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
  const [here, there] = [join(w.dir, 'files/whole', big!.name), join(to, 'files', big!.name)];
  const spoil = (path: string): void => {
    const bytes = readFileSync(path);
    bytes[bytes.length - 1]! ^= 1;
    writeFileSync(path, bytes);
  };
  const some = (n = 6): BackupReport[] => Array.from({ length: n }, () => ((w.now += 1000), tool.backup(w.places(to), { days: 99 })));

  spoil(there);
  const fixed = some();
  assert.deepEqual([fixed.filter((r) => r.repaired === 1).length, fixed.every((r) => r.ok)], [1, true]);
  assert.equal(readFileSync(there, 'utf8'), LONG);
  // 控えからなくなっていても同じ
  rmSync(there);
  assert.equal(good(some(1)[0]!).added, 1);

  spoil(here);
  const lastGood = w.now;
  const found = some();
  const bad = found.filter((r) => !r.ok);
  assert.ok(bad.length >= 1 && bad.every((r) => r.saved && r.broken === 1), JSON.stringify(found));
  assert.ok(bad.every((r) => Date.parse(r.lastOk!) >= lastGood && r.lastOk !== r.at));
  assert.equal(readFileSync(there, 'utf8'), LONG);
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
  const there = join(to, 'files', big!.name);
  writeFileSync(there, LONG.replace('長', '短'));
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

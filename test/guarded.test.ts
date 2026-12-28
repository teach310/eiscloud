import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { cpSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, symlinkSync, truncateSync, writeFileSync } from 'node:fs';
import { join, relative } from 'node:path';
import { test } from 'node:test';
import { DAY, World } from './harness.ts';
import { BIN, KEY_FILE } from './process.ts';
import { tool } from './testkit.ts';

/** 中身のあるサーバーと、2回分の控え。3回目で足すファイルも1つある */
async function scene() {
  const w = new World();
  w.restore(w.backup());
  const one = await w.device(w.person('one'));
  const g = await one.create('notes', 'private');
  const add = async (n: number, text: string) => {
    const id = await one.cloud.addFile(g, new Blob([text]));
    await one.cloud.write((x) => x.put(g, `f${n}`, 'x', [id]));
    for (let i = 0; i < 2; i++) {
      await one.sync();
      assert.equal(await one.cloud.sendFiles(), 'ok');
    }
  };
  const to = join(w.dir, 'to');
  mkdirSync(to);
  await add(0, 'a'.repeat(40));
  await add(1, 'b'.repeat(50));
  assert.ok(tool.backup(w.places(to), { new: true }).ok);
  w.now += DAY;
  assert.ok(tool.backup(w.places(to)).ok);
  w.now += DAY;
  await add(2, 'c'.repeat(60));
  return { w, to, whole: join(w.places(to).files, 'whole') };
}
/** フォルダの中の、名前と中身 */
const contents = (dir: string): Record<string, string> => Object.fromEntries(readdirSync(dir).sort().map((n) => [n, readFileSync(join(dir, n), 'latin1')]));
/** 下にあるファイル全部の、大きさとハッシュ */
const everything = (dir: string): Record<string, { size: number; hash: string }> =>
  Object.fromEntries(readdirSync(dir, { recursive: true, withFileTypes: true }).filter((e) => e.isFile()).map((e) => join(e.parentPath, e.name)).sort().map((path) => {
    const bytes = readFileSync(path);
    return [relative(dir, path), { size: bytes.length, hash: createHash('sha256').update(bytes).digest('hex') }];
  }));
const isLink = (path: string): boolean => lstatSync(path, { throwIfNoEntry: false })?.isSymbolicLink() ?? false;
const lists = (to: string): string[] => readdirSync(to).filter((n) => n.endsWith('.list')).sort();
const elsewhere = (w: World, to: string) => {
  const dir = join(w.dir, `e${Math.random()}`);
  mkdirSync(dir);
  return { path: join(dir, 'x.db'), files: join(dir, 'x.files'), to, now: w.now };
};

test('控えのフォルダに、リンクやパイプがあったら、たどらず、消さず、待たずに、見慣れないものがあると伝える。古い世代も片づけない', async () => {
  const { w, to, whole } = await scene();
  const originals = contents(whole);
  const [old] = lists(to) as [string];
  const [name] = readdirSync(join(to, 'files')) as [string];
  const replace = (path: string, put: (path: string) => void) => (at: string) => {
    if (existsSync(join(at, path))) renameSync(join(at, path), join(w.dir, `away-${Math.random()}`));
    put(join(at, path));
  };
  const link = (target: string) => (path: string) => symlinkSync(target, path);
  const fifo = (path: string) => void execFileSync('mkfifo', [path]);
  const newest = lists(to).at(-1)!.replace('.list', '');
  const cases: Record<string, (at: string) => void> = {
    'files を、サーバーの置き場へのリンクに（絶対の道）': replace('files', link(whole)),
    'files を、サーバーの置き場へのリンクに（相対の道）': replace('files', (path) => symlinkSync(relative(join(path, '..'), whole), path)),
    'files を、ファイルに': replace('files', (path) => writeFileSync(path, 'x')),
    'files を、パイプに': replace('files', fifo),
    'ファイルの1つを、リンクに': replace(`files/${name}`, link(join(whole, Object.keys(originals)[0]!))),
    'ファイルの1つを、フォルダに': replace(`files/${name}`, (path) => mkdirSync(path)),
    '覚えのない名前のリンク': replace('files/x', link('/nowhere')),
    '書きかけを、リンクに': replace(`files/${'0'.repeat(32)}.part`, link(join(w.dir, 'victim'))),
    '書きかけを、パイプに': replace(`files/${'0'.repeat(32)}.part`, fifo),
    '一覧を、リンクに': replace(old, link(join(w.dir, 'victim'))),
    '一覧を、パイプに': replace(old, fifo),
    '印を、リンクに': replace('eiscloud-backup', link(join(w.dir, 'victim'))),
    '印を、パイプに': replace('eiscloud-backup', fifo),
    '印を、フォルダに': replace('eiscloud-backup', (path) => mkdirSync(path)),
    '一覧を、フォルダに': replace(old, (path) => mkdirSync(path)),
    '写しを、フォルダに': replace(`${newest}.db`, (path) => mkdirSync(path)),
  };
  writeFileSync(join(w.dir, 'victim'), 'keep');
  for (const [what, spoil] of Object.entries(cases)) {
    const at = join(w.dir, `to-${Math.random()}`);
    cpSync(to, at, { recursive: true });
    spoil(at);
    const names = () => execFileSync('find', [at, '-printf', '%P %y %l\n'], { encoding: 'utf8' }).split('\n').sort();
    const before = process.platform === 'linux' ? names() : [];
    const r = tool.backup(w.places(at), { days: 0, weeks: 0 });
    assert.deepEqual([r.ok, r.saved, r.error, r.dropped], [false, false, 'strange', 0], what);
    // 何が、どこにあるかを言う
    const kind = /リンク/.test(what) ? 'link' : /パイプ/.test(what) ? 'pipe' : /フォルダに/.test(what) ? 'folder' : 'file';
    assert.equal(r.strange!.kind, kind, what);
    assert.ok(existsSync(join(at, r.strange!.path)) || isLink(join(at, r.strange!.path)), what);
    if (process.platform === 'linux') assert.deepEqual(names(), before, what);
    assert.deepEqual(contents(whole), originals, what);
    assert.equal(readFileSync(join(w.dir, 'victim'), 'utf8'), 'keep', what);
    // 読む側も同じ。files の下は、確認する側と戻す側が開いたときに気づく
    if (!what.includes('覚えのない') && !what.includes('書きかけ')) {
      assert.equal(tool.check(w.places(at)).error, 'strange', what);
      const back = tool.restore(elsewhere(w, at));
      assert.deepEqual([back.error, back.strange], ['strange', r.strange], what);
    }
    // 言われたものを取り除けば、戻せる。その中身が控えになくなった分は、--lacking で
    rmSync(join(at, r.strange!.path), { recursive: true });
    assert.equal(tool.restore(elsewhere(w, at), { lacking: true }).error, null, what);
  }
  // 置き場所までの道にリンクがあるのは、置いた人の指定
  symlinkSync(to, join(w.dir, 'way'));
  const r = tool.backup(w.places(join(w.dir, 'way')));
  assert.deepEqual([r.ok, r.added], [true, 1]);
  assert.equal(tool.restore(elsewhere(w, join(w.dir, 'way'))).error, null);
  // 使う人には、言葉で伝える
  const say = () => {
    const shown = spawnSync(BIN, ['check', to, '--key-file', KEY_FILE], { encoding: 'utf8' });
    assert.equal(shown.status, 1);
    return shown.stderr;
  };
  symlinkSync(whole, join(to, 'x'));
  assert.match(say(), /控えのフォルダの x が、リンクになっています[^]*取り除く/);
  rmSync(join(to, 'x'));
  // 名前は、だれが付けたか分からない。画面を変える文字は、そのまま出さない
  symlinkSync(whole, join(to, 'a\x1b[2J\n"b'));
  assert.match(say(), /の a\\u\{1b\}\[2J\\n\\"b が、リンクに/);
  assert.equal(tool.backup(w.places(to)).strange!.path, 'a\\u{1b}[2J\\n\\"b');
  w.end();
});

test('控えを取る間のどの瞬間に、フォルダや書きかけをリンクに替えられても、控えの外のファイルは変わらず、前の控えも消えない', async () => {
  const { w, to, whole } = await scene();
  const originals = contents(whole);
  const victim = join(w.dir, 'victim');
  writeFileSync(victim, 'v'.repeat(500));
  // 次の控えが書くものの名前
  const trial = join(w.dir, 'trial');
  cpSync(to, trial, { recursive: true });
  const { steps } = tool.backup(w.places(trial));
  const added = readdirSync(join(trial, 'files')).filter((n) => !existsSync(join(to, 'files', n)));
  const stem = lists(trial).at(-1)!.replace('.list', '');
  assert.equal(added.length, 1);
  const targets: [string, string][] = [
    ['files', whole], ['files', relative(to, whole)], [`files/${added[0]}.part`, victim], [`files/${added[0]}`, victim],
    [`${stem}.db.part`, victim], [`${stem}.db`, victim], [`${stem}.list.part`, victim], ['eiscloud-backup', victim],
  ];
  let swaps = 0;
  for (const [path, target] of targets) {
    for (let at = 1; at <= steps; at++) {
      const place = join(w.dir, 'place');
      cpSync(to, place, { recursive: true });
      const header = JSON.stringify({ op: 'swap', path: join(place, path), to: target, away: join(w.dir, 'away') });
      const r = tool.backup(w.places(place), { days: 0, weeks: 0, then: [{ at, header }] });
      const what = `${path} → ${target} を ${at} 回目に`;
      assert.deepEqual(contents(whole), originals, what);
      assert.equal(readFileSync(victim, 'utf8'), 'v'.repeat(500), what);
      if (existsSync(join(w.dir, 'away'))) {
        swaps++;
        assert.ok(isLink(join(place, path)), `${what}：リンクを消さない`);
        // もう触ったあとで替えられたのなら、次の回に気づく
        if (r.error === null) assert.equal(tool.backup(w.places(place)).error, 'strange', what);
        else assert.equal(r.error, 'strange', what);
        assert.ok(lists(place).length >= 2, what);
        rmSync(join(w.dir, 'away'), { recursive: true });
      }
      rmSync(place, { recursive: true });
    }
  }
  assert.ok(swaps > steps * 3, `${swaps}`);
  w.end();
});

test('控えや戻しの間のどの瞬間に、控えのフォルダそのものを替えられても、はじめに開いたフォルダだけを使い、控えが指定した場所になければ失敗にする', async () => {
  const { w, to } = await scene();
  // 替えられた先。データベースと、控えと同じ形の名前と、本物の印がある
  const home = join(w.dir, 'home');
  cpSync(to, home, { recursive: true });
  for (const name of ['eiscloud.db', 'eiscloud.db-wal', '20200101-000000.db', '20200101-000000.list.part', `files/${'0'.repeat(32)}`]) writeFileSync(join(home, name), 'keep');
  const before = everything(home);
  const [place, away] = [join(w.dir, 'place'), join(w.dir, 'away')];
  const swapping = (at: number, run: (then: { at: number; header: string }[]) => void, target: string | null = home) => {
    cpSync(to, place, { recursive: true });
    run([{ at, header: JSON.stringify({ op: 'swap', path: place, away, ...(target === null ? {} : { to: target }) }) }]);
    assert.ok(target === home ? isLink(place) : existsSync(away), `${at} 回目に替えた`);
    assert.deepEqual(everything(home), before, `${at} 回目に`);
    rmSync(place, { recursive: true, force: true });
    rmSync(away, { recursive: true });
  };
  const trial = join(w.dir, 'trial');
  cpSync(to, trial, { recursive: true });
  // 印を読む前から、片づけの終わりまで。古い世代を消す回にする
  const { steps, dropped } = tool.backup(w.places(trial), { days: 0, weeks: 0 });
  assert.equal(dropped, 1);
  const record = join(w.dir, readdirSync(w.dir).find((n) => n.endsWith('.backup-ok'))!);
  const old = '2020-01-01T00:00:00.000Z';
  // リンクに替える、名前を変えるだけ、空のフォルダを代わりに置く
  for (const target of [home, null, '']) {
    const oks: boolean[] = [];
    for (let at = 1; at <= steps; at++) {
      writeFileSync(record, `${old}\n`);
      swapping(at, (then) => {
        const r = tool.backup(w.places(place), { days: 0, weeks: 0, then });
        // 指定した場所には控えがないので、成功とは言わない
        assert.deepEqual([r.ok, r.saved, r.error, r.lastOk], r.ok ? [true, true, null, r.at] : [false, false, 'moved', old], `${at} 回目に`);
        assert.deepEqual([r.added, r.dropped], [1, 1], `${at} 回目に`);
        assert.deepEqual([lists(away).length, tool.check(w.places(away)).error], [2, null], '控えは、はじめに開いたほうに入る');
        oks.push(r.ok);
      }, target);
    }
    // 成功と言えるのは、最後に比べたあとに替えられたときだけ。そのあとは、サーバーの側に記録を残すだけ
    const compared = oks.indexOf(true);
    assert.ok(compared > 0 && steps - compared < 15 && oks.slice(compared).every(Boolean), `${steps} 回のうち ${compared} 回`);
  }
  const good = elsewhere(w, to);
  const restoring = tool.restore(good).steps;
  for (let at = 1; at <= restoring; at++) {
    swapping(at, (then) => {
      const there = elsewhere(w, place);
      assert.equal(tool.restore(there, { then }).error, null, `${at} 回目に`);
      assert.deepEqual(contents(join(there.files, 'whole')), contents(join(good.files, 'whole')));
    });
  }
  const checking = tool.check(w.places(to)).steps;
  for (let at = 1; at <= checking; at++) {
    swapping(at, (then) => {
      const c = tool.check(w.places(place), { then });
      assert.deepEqual([c.error, c.bad, c.unread], [null, 0, 0], `${at} 回目に`);
    });
  }
  w.end();
});

test('控えが作る名前とちょうど同じ形でないものは、似ていても、消さず、数えない', async () => {
  const { w, to } = await scene();
  const hex = 'abcdef0123456789'.repeat(2);
  const others = [
    'x.db', 'eiscloud.db', 'old.list', 'notes.bad', 'movie.part', '20300101-000000.db-wal', '20300101-00000.db', '20300101_000000.list', 'eiscloud-backup.old',
    'files/x.part', `files/${hex.toUpperCase()}`, `files/${hex.toUpperCase()}.part`, `files/+${hex.slice(1)}.part`, `files/${hex}.db`,
  ];
  for (const name of others) writeFileSync(join(to, name), 'x'.repeat(10_000));
  // こちらは、控えの残り
  const ours = ['20200101-000000.db', '20200101-000000.list.part', '20200101-000000.db.part', 'eiscloud-backup.part', `files/${hex}`, `files/${hex}.part`];
  for (const name of ours) writeFileSync(join(to, name), 'x');
  const r = tool.backup(w.places(to), { days: 0, weeks: 0 });
  assert.deepEqual([r.ok, r.damaged, r.dropped], [true, 0, 1]);
  for (const name of others) assert.equal(readFileSync(join(to, name), 'utf8').length, 10_000, name);
  for (const name of ours) assert.ok(!existsSync(join(to, name)), name);
  const size = Object.entries(everything(to)).filter(([name]) => !others.includes(name) && name !== 'eiscloud-backup').reduce((sum, [, f]) => sum + f.size, 0);
  assert.equal(r.total, size);
  // 上限いっぱいで場所を空けるときも、ほかの人のものは、空くものにも、使っているものにも数えない
  w.now += DAY;
  const next = tool.backup(w.places(to), { limit: size + 200_000, days: 0, weeks: 0 });
  assert.deepEqual([next.ok, next.error], [true, null]);
  for (const name of others) assert.ok(existsSync(join(to, name)), name);
  w.end();
});

test('戻す間のどの瞬間に、控えのファイルをリンクに替えられても、たどらずに失敗にするか、正しく戻る', async () => {
  const { w, to, whole } = await scene();
  const good = elsewhere(w, to);
  const { steps } = tool.restore(good);
  const expected = contents(join(good.files, 'whole'));
  const [name] = readdirSync(join(to, 'files')) as [string];
  const seen = new Set<string | null>();
  for (const path of ['files', `files/${name}`, lists(to).at(-1)!, lists(to).at(-1)!.replace('.list', '.db')]) {
    for (let at = 1; at <= steps; at++) {
      const place = join(w.dir, 'place');
      cpSync(to, place, { recursive: true });
      const header = JSON.stringify({ op: 'swap', path: join(place, path), to: whole, away: join(w.dir, 'away') });
      const there = elsewhere(w, place);
      const r = tool.restore(there, { then: [{ at, header }] });
      seen.add(r.error);
      if (r.error === null) assert.deepEqual(contents(join(there.files, 'whole')), expected);
      else assert.equal(r.error, 'strange', `${path} を ${at} 回目に`);
      rmSync(place, { recursive: true });
      rmSync(join(w.dir, 'away'), { recursive: true });
    }
  }
  assert.deepEqual([...seen].sort(), [null, 'strange']);
  w.end();
});

test('短く切れたファイルは、壊れているものとして数え、中身なしでなら戻せる。読めないだけのものとは分ける', async () => {
  const { w, to } = await scene();
  const [name] = readdirSync(join(to, 'files')) as [string];
  const path = join(to, 'files', name);
  const whole = readFileSync(path);
  for (const size of [0, 1, 47, 48, 49, whole.length - 1]) {
    writeFileSync(path, whole);
    truncateSync(path, size);
    const c = tool.check(w.places(to));
    assert.deepEqual([c.bad, c.unread], [1, 0], `${size}`);
    assert.equal(tool.restore(elsewhere(w, to)).error, 'damaged_files', `${size}`);
    const r = tool.restore(elsewhere(w, to), { lacking: true });
    assert.deepEqual([r.error, r.lacking], [null, 1], `${size}`);
  }
  // 読めないだけなら、--lacking でも、ないことにしない
  writeFileSync(path, whole);
  const lies = [{ end: name, blind: true }];
  assert.equal(tool.check(w.places(to), { lies }).unread, 1);
  assert.equal(tool.restore(elsewhere(w, to), { lacking: true, lies }).error, 'unread');
  // データベースの写しも同じ
  const db = join(to, lists(to).at(-1)!.replace('.list', '.db'));
  truncateSync(db, 1000);
  assert.equal(tool.check(w.places(to), { name: lists(to).at(-1)!.replace('.list', '') }).error, 'damaged_list');
  w.end();
});

test('取った順と日時の順が合わない世代を選んだら、そのことを伝える', async () => {
  const { w, to } = await scene();
  const hidden = join(w.dir, 'hidden');
  mkdirSync(hidden);
  for (let i = 0; i < 2; i++, w.now += DAY) assert.ok(tool.backup(w.places(to)).ok);
  // 新しいほうの世代を隠し、もう1つ取らせてから、元に戻す
  const [first, ...rest] = lists(to).map((n) => n.replace('.list', '')) as [string];
  assert.ok(first);
  for (const n of rest) for (const end of ['.list', '.db']) renameSync(join(to, n + end), join(hidden, n + end));
  assert.ok(tool.backup(w.places(to)).ok);
  const last = lists(to).at(-1)!.replace('.list', '');
  assert.equal(tool.restore(elsewhere(w, to)).later, null, '見えていなければ、分からない');
  for (const n of readdirSync(hidden)) renameSync(join(hidden, n), join(to, n));
  const chosen = rest.at(-1)!;
  assert.deepEqual([chosen, last].sort(), [chosen, last]);
  const c = tool.check(w.places(to));
  assert.deepEqual([c.error, c.name, c.later], [null, chosen, last]);
  const r = tool.restore(elsewhere(w, to));
  assert.deepEqual([r.error, r.name, r.later], [null, chosen, last]);
  assert.equal(tool.restore(elsewhere(w, to), { name: chosen }).later, null, '時点を選んだのなら、言わない');
  const run = (...args: string[]) => {
    const dir = elsewhere(w, to);
    const out = spawnSync(BIN, args, { env: { ...process.env, EISCLOUD_DB: dir.path }, encoding: 'utf8' });
    return `${out.status} ${out.stdout}${out.stderr}`;
  };
  assert.match(run('backups', to), /^0 [^]*日時の順が合いません/);
  // 部分の大きさが試験用なので、本番の実行ファイルではファイルを開けない
  assert.match(run('restore', to, '--lacking'), new RegExp(`^0 [^]*${chosen} は、取った順で一番新しい控えですが、日時は ${last} のほうがあと`));
  w.end();
});

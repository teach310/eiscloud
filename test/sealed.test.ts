import assert from 'node:assert/strict';
import { copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import { DAY, Device, World } from './harness.ts';
import { Opener, TEST_KEY, rootOf, seal } from './sealed.ts';
import { PART, tool } from './testkit.ts';

// 控えの暗号。形は docs/design.md の「控えの暗号」。取り方と戻し方の決まりは test/backup.test.ts で見る
const DB_PART = 4 * 1024 * 1024;
const OTHER_KEY = '000G-40R4-0M30-E209-185G-R38E-1W81-24GK-2GAH-C5RR-34D1-P70X-3RFT-XW8R';
const SECRETS = { person: 'himitsu-no-hito', service: 'himitsu-service', data: 'himitsu-no-nakami', item: 'himitsu-item', file: 'himitsu-no-file:'.repeat(4) };

interface Scene { w: World; to: string; one: Device; g: string; ids: string[] }
async function scene(): Promise<Scene> {
  const w = new World();
  w.restore(w.backup());
  const one = await w.device(w.person(SECRETS.person));
  const g = await one.create(SECRETS.service, 'family');
  const ids: string[] = [];
  for (const text of [SECRETS.file, SECRETS.file.toUpperCase(), '']) {
    const id = await one.cloud.addFile(g, new Blob([text]));
    ids.push(id);
    await one.cloud.write((x) => x.put(g, `${SECRETS.item}${ids.length}`, SECRETS.data, [id]));
  }
  for (let i = 0; i < 2; i++) {
    await one.sync();
    assert.equal(await one.cloud.sendFiles(), 'ok');
  }
  const to = join(w.dir, 'to');
  mkdirSync(to);
  return { w, to, one, g, ids };
}
const good = (s: Scene, more = {}) => {
  const r = tool.backup(s.w.places(s.to), { new: true, ...more });
  assert.ok(r.ok, JSON.stringify(r));
  return r;
};
const elsewhere = (w: World, to: string, more: object = {}) => {
  const dir = join(w.dir, `e${Math.random()}`);
  mkdirSync(dir);
  return { path: join(dir, 'x.db'), files: join(dir, 'x.files'), to, now: w.now, ...more };
};
const walk = (dir: string): string[] => readdirSync(dir, { withFileTypes: true, recursive: true }).filter((e) => e.isFile()).map((e) => join(e.parentPath, e.name));
const flip = (path: string, at: number): void => {
  const bytes = readFileSync(path);
  bytes[at < 0 ? bytes.length + at : at]! ^= 1;
  writeFileSync(path, bytes);
};

/** サーバーのプログラムを使わずに、控えのフォルダを全部開ける */
function openAll(to: string, opener: Opener, part: number): { server: string; lists: Map<string, string>; dbs: Map<string, Buffer>; files: Map<string, Buffer> } {
  const mark = /^eiscloud-backup 1\nkey ([0-9a-f]{32})\nserver ([0-9a-f]+)\nend [0-9a-f]{64}\n$/.exec(readFileSync(join(to, 'eiscloud-backup'), 'utf8'))!;
  assert.equal(mark[1], opener.id);
  const server = opener.open('mark', 'eiscloud-backup', null, DB_PART, Buffer.from(mark[2]!, 'hex')).toString();
  const [lists, dbs, files] = [new Map<string, string>(), new Map<string, Buffer>(), new Map<string, Buffer>()];
  for (const name of readdirSync(to).filter((n) => n.endsWith('.list')).map((n) => n.slice(0, -5))) {
    const text = opener.open('list', name, null, DB_PART, readFileSync(join(to, `${name}.list`))).toString();
    lists.set(name, text);
    const [first, n, at, lacking, serverLine, checked, db, ...rest] = text.trimEnd().split('\n');
    assert.deepEqual([first, serverLine], ['eiscloud-backup 1', `server ${server}`]);
    for (const line of [n, at, lacking, checked]) assert.match(line!, /^(n|at|lacking|checked) /);
    const [, size, hash] = db!.split(' ');
    const bytes = opener.open('database', name, hash!, DB_PART, readFileSync(join(to, `${name}.db`)));
    assert.deepEqual([bytes.length, rootOf(bytes, DB_PART)], [Number(size), hash]);
    dbs.set(name, bytes);
    assert.match(rest.pop()!, /^end /);
    for (const line of rest) {
      const [id, size, hash] = line.split(' ') as [string, string, string];
      const file = opener.open('file', Buffer.from(id, 'hex'), hash, part, readFileSync(join(to, 'files', opener.name(id))));
      assert.deepEqual([file.length, rootOf(file, part)], [Number(size), hash]);
      files.set(id, file);
    }
  }
  return { server, lists, dbs, files };
}

test('design.md に書いた形だけで、サーバーのプログラムを使わずに、控えを全部開けられる', async () => {
  const s = await scene();
  good(s);
  s.w.now += DAY;
  good(s);
  const all = openAll(s.to, new Opener(), PART);
  assert.equal(all.server, s.w.app.id);
  assert.equal(all.lists.size, 2);
  assert.deepEqual([...all.files.values()].map(String).sort(), ['', SECRETS.file, SECRETS.file.toUpperCase()].sort());
  const path = join(s.w.dir, 'opened.db');
  writeFileSync(path, [...all.dbs.values()][1]!);
  const db = new DatabaseSync(path, { readOnly: true });
  assert.equal(db.prepare('SELECT count(*) AS n FROM items WHERE data LIKE ?').get(`%${SECRETS.data}%`)!['n'], 3);
  db.close();
  s.w.end();
});

test('控えのフォルダのどのバイトにも、中身、名前、ID、ハッシュ、鍵が出てこない', async () => {
  const s = await scene();
  // 途中で止まった書きかけも見る
  for (let die = 5; die < 90; die += 6) {
    rmSync(s.to, { recursive: true });
    mkdirSync(s.to);
    tool.backup(s.w.places(s.to), { new: true, die, onlyTo: true });
    look();
  }
  good(s);
  s.w.now += DAY;
  good(s);
  look();
  function look(): void {
    const rows = s.w.app.db.all<{ name: string; id: string; hash: string; person: string }>('SELECT name, id, hash, person FROM files');
    const { value } = s.w.app.db.get<{ value: string }>('SELECT value FROM secret')!;
    const secrets = [
      ...Object.values(SECRETS), SECRETS.file.toUpperCase(), s.g, s.w.app.id, value, s.one.key, TEST_KEY, TEST_KEY.replaceAll('-', ''), 'SQLite format', 'CREATE TABLE',
      ...rows.flatMap((r) => [r.name, r.id, r.hash, r.person]),
    ];
    const raw = [...secrets.map((t) => Buffer.from(t)), new Opener().raw, ...secrets.filter((t) => /^([0-9a-f]{2}){16,}$/.test(t)).map((t) => Buffer.from(t, 'hex'))];
    // 1つの部分は 8 バイトなので、短い切れ端でも探す
    raw.push(...[SECRETS.file, SECRETS.file.toUpperCase()].map((t) => Buffer.from(t.slice(0, PART))), Buffer.from('himitsu'), Buffer.from('HIMITSU'));
    for (const path of walk(s.to)) {
      const bytes = readFileSync(path);
      for (const [n, secret] of raw.entries()) assert.ok(!bytes.includes(secret) && !path.slice(s.to.length).includes(secret.toString()), `${path} に ${n} 番目`);
    }
  }
  s.w.end();
});

test('1バイトの書き換え、切り取り、入れ替え、並べ替えに、どれも気づき、戻さない', async () => {
  const s = await scene();
  good(s, { days: 9 });
  await s.one.put(s.g, 'more', '2回目');
  await s.one.sync();
  s.w.now += DAY;
  good(s, { days: 9 });
  const [newest, before] = tool.list(s.w.places(s.to)).names as [string, string];
  const kept = join(s.w.dir, 'kept');
  cpSync(s.to, kept, { recursive: true });
  const at = (name: string) => join(s.to, name);
  /** 変えてから、確認でも、戻しでも気づくことを見る */
  const notices = (what: string, change: () => void, error?: string): void => {
    rmSync(s.to, { recursive: true });
    cpSync(kept, s.to, { recursive: true });
    change();
    const c = tool.check(s.w.places(s.to));
    const seen = c.error !== null || c.badDb || c.bad > 0 || c.newer > 0 || c.badMark;
    assert.ok(seen, `${what}: ${JSON.stringify(c)}`);
    const named = tool.restore(elsewhere(s.w, s.to), { name: newest });
    if (error !== undefined) assert.equal(named.error, error, what);
  };
  const files = readdirSync(at('files')).map((n) => `files/${n}`);
  const big = files.filter((n) => readFileSync(at(n)).length > 100);
  assert.equal(big.length, 2);
  // 一覧と、ファイルの全部のバイト。印と写しは、ところどころ
  for (let n = 0; n < readFileSync(at(`${newest}.list`)).length; n += 7) notices(`一覧の ${n}`, () => flip(at(`${newest}.list`), n), 'damaged_list');
  for (let n = 0; n < readFileSync(at(big[0]!)).length; n += 5) notices(`ファイルの ${n}`, () => flip(at(big[0]!), n), 'damaged_files');
  for (const n of [0, 23, 24, 5000, -17, -16, -1]) notices(`写しの ${n}`, () => flip(at(`${newest}.db`), n), 'damaged_database');
  for (let n = 0; n < readFileSync(at('eiscloud-backup')).length; n += 11) notices(`印の ${n}`, () => flip(at('eiscloud-backup'), n));
  for (const file of [`${newest}.list`, `${newest}.db`, ...files]) {
    const bytes = readFileSync(at(file));
    for (const cut of [0, 1, 40, 48, bytes.length - 48, bytes.length - 1]) {
      if (cut >= 0 && cut < bytes.length) notices(`${file} を ${cut} で切る`, () => writeFileSync(at(file), bytes.subarray(0, cut)));
    }
    notices(`${file} の後ろに足す`, () => writeFileSync(at(file), Buffer.concat([bytes, bytes.subarray(-48)])));
    // 一覧だけがない世代は、書いている途中で止まったものと見分けられない（docs/design.md の弱点）
    if (!file.endsWith('.list')) notices(`${file} がない`, () => rmSync(at(file)));
  }
  // 部分の並べ替え
  notices('部分の入れ替え', () => {
    const b = readFileSync(at(big[0]!));
    writeFileSync(at(big[0]!), Buffer.concat([b.subarray(48, 96), b.subarray(0, 48), b.subarray(96)]));
  }, 'damaged_files');
  notices('ファイルどうしの入れ替え', () => {
    renameSync(at(big[0]!), at('files/x'));
    renameSync(at(big[1]!), at(big[0]!));
    renameSync(at('files/x'), at(big[1]!));
  }, 'damaged_files');
  // 同じ位置の部分だけを、別のファイルから持ってくる
  notices('部分を別のファイルから', () => {
    const [a, b] = big.map((n) => readFileSync(at(n))) as [Buffer, Buffer];
    writeFileSync(at(big[0]!), Buffer.concat([b.subarray(0, 48), a.subarray(48)]));
  }, 'damaged_files');
  notices('前の一覧を新しい名前で', () => copyFileSync(at(`${before}.list`), at(`${newest}.list`)), 'damaged_list');
  notices('前の写しを新しい名前で', () => copyFileSync(at(`${before}.db`), at(`${newest}.db`)));
  notices('世代ごと入れ替え', () => {
    for (const end of ['.list', '.db']) copyFileSync(at(`${before}${end}`), at(`${newest}${end}`));
  }, 'damaged_list');
  s.w.end();
});

test('同じ鍵を使う別のサーバーの世代や印を持ち込んでも、使わない', async () => {
  const [s, other] = [await scene(), await scene()];
  good(s);
  other.w.now += DAY;
  good(other);
  const [name] = tool.list(other.w.places(other.to)).names;
  for (const end of ['.list', '.db']) copyFileSync(join(other.to, `${name}${end}`), join(s.to, `${name}${end}`));
  const list = tool.list(s.w.places(s.to));
  assert.deepEqual([list.names.length, list.damaged], [1, 1]);
  copyFileSync(join(other.to, 'eiscloud-backup'), join(s.to, 'eiscloud-backup'));
  assert.equal(tool.backup(s.w.places(s.to)).error, 'other_server');
  s.w.end();
  other.w.end();
});

test('違う鍵では開けず、何も書かない。違う鍵、壊れた控え、読めない控えを、別の言葉で伝える', async () => {
  const s = await scene();
  good(s);
  s.w.now += DAY;
  const wrong = { ...s.w.places(s.to), key: OTHER_KEY };
  const names = walk(s.to);
  const before = names.map((n) => readFileSync(n));
  for (const more of [{}, { new: true }]) assert.deepEqual([tool.backup(wrong, more).error, tool.backup(wrong, more).saved], ['other_key', false]);
  assert.deepEqual([tool.check(wrong).error, tool.list(wrong).error, tool.restore(elsewhere(s.w, s.to, { key: OTHER_KEY })).error], ['other_key', 'other_key', 'other_key']);
  assert.deepEqual(walk(s.to), names);
  assert.deepEqual(names.map((n) => readFileSync(n)), before);

  const mark = join(s.to, 'eiscloud-backup');
  const [list] = readdirSync(s.to).filter((n) => n.endsWith('.list'));
  const kept = readFileSync(mark);
  // 印が壊れているか、なくなっていても、一覧が開ければ鍵は合っている。戻せるが、書き足しはしない
  for (const spoil of [() => flip(mark, 5), () => flip(mark, 30), () => rmSync(mark), () => writeFileSync(mark, '')]) {
    writeFileSync(mark, kept);
    spoil();
    assert.deepEqual([tool.check(s.w.places(s.to)).error, tool.check(s.w.places(s.to)).badMark], [null, true]);
    assert.equal(tool.restore(elsewhere(s.w, s.to)).error, null);
    assert.equal(tool.backup(s.w.places(s.to), { new: true }).error, 'damaged_mark');
    // 鍵が違うのか、一覧が壊れているのかは、決められない
    assert.equal(tool.check(wrong).error, 'damaged_mark');
    assert.equal(tool.backup(wrong, { new: true }).error, 'damaged_mark');
  }
  // 目印だけを違う鍵のものにされても、一覧が開ければ使う
  const other = await scene();
  assert.ok(tool.backup({ ...other.w.places(other.to), key: OTHER_KEY }, { new: true }).ok);
  copyFileSync(join(other.to, 'eiscloud-backup'), mark);
  assert.deepEqual([tool.check(s.w.places(s.to)).error, tool.check(s.w.places(s.to)).badMark], [null, true]);
  assert.equal(tool.backup(s.w.places(s.to)).error, 'other_key');
  writeFileSync(mark, kept);
  assert.equal(tool.check(s.w.places(s.to), { lies: [{ end: '.list', blind: true }] }).error, 'unread');
  assert.equal(tool.check(s.w.places(s.to), { lies: [{ end: '', blind: true }] }).error, 'unread');
  flip(join(s.to, list!), 50);
  assert.equal(tool.check(s.w.places(s.to)).error, 'damaged_list');
  assert.equal(tool.restore(elsewhere(s.w, s.to)).error, 'damaged_list');
  s.w.end();
  other.w.end();
});

test('データベースの写しの書きかけは、同じ時刻、同じ大きさでも、別の回のものと混ざらない。混ぜられても気づく', async () => {
  const s = await scene();
  // 写しが、いくつもの部分になる大きさ
  for (let i = 0; i < 45; i++) await s.one.put(s.g, `big${i}`, `${i % 10}`.repeat(200_000));
  await s.one.sync();
  const change = (c: string): void => {
    s.w.app.db.run("UPDATE items SET data = '\"' || replace(hex(zeroblob(100000)), '00', ?) || '\"' WHERE id LIKE 'big%'", c.repeat(2));
  };
  const part = (dir = s.to): string | undefined => readdirSync(dir).find((n) => n.endsWith('.db.part'));
  const contents = (dir: string): string[] => {
    const at = elsewhere(s.w, dir);
    assert.equal(tool.restore(at).error, null);
    const db = new DatabaseSync(at.path, { readOnly: true });
    const rows = db.prepare("SELECT DISTINCT substr(data, 2, 3) AS c FROM items WHERE id LIKE 'big%'").all().map((r) => String(r['c']));
    db.close();
    return rows;
  };
  const again = (): void => {
    rmSync(s.to, { recursive: true });
    mkdirSync(s.to);
  };
  // 前の回が書きかけたあと、中身だけが変わった
  let caught = 0;
  for (let die = 1; caught < 3; die++) {
    again();
    change('a');
    const r = tool.backup(s.w.places(s.to), { new: true, die, onlyTo: true });
    assert.ok(r.error);
    if (part() === undefined || readFileSync(join(s.to, part()!)).length < DB_PART + 40) continue;
    caught++;
    const old = readFileSync(join(s.to, part()!)).subarray(0, DB_PART + 40);
    change('b');
    good(s);
    assert.deepEqual(contents(s.to), ['bbb']);
    const [name] = tool.list(s.w.places(s.to)).names;
    const whole = readFileSync(join(s.to, `${name}.db`));
    assert.ok(whole.length > 2 * (DB_PART + 40));
    assert.equal(part(), undefined);
    // できあがった写しの一部だけを、前の回のものに替える
    writeFileSync(join(s.to, `${name}.db`), Buffer.concat([old, whole.subarray(old.length)]));
    const c = tool.check(s.w.places(s.to));
    assert.deepEqual([c.error, c.badDb], [null, true]);
    assert.equal(tool.restore(elsewhere(s.w, s.to)).error, 'damaged_database');
  }
  s.w.end();
});

test('ここに置いた、形を決めたときの控えを、いまの版でも開ける', () => {
  // draft-irtf-cfrg-xchacha-03 の A.3.1。ここで使う開け方が正しいこと
  const range = (from: number, n: number) => Buffer.from(Array.from({ length: n }, (_, i) => from + i));
  const text = "Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
  const sealed = seal(range(0x80, 32), range(0x40, 24), Buffer.from('50515253c0c1c2c3c4c5c6c7', 'hex'), Buffer.from(text)).toString('hex');
  assert.ok(sealed.slice(48).startsWith('bd6d179d3e83d43b9576579493c0e939') && sealed.endsWith('c0875924c1c7987947deafd8780acf49'));

  const to = join(import.meta.dirname, 'backup-v1');
  assert.equal(readFileSync(join(to, 'KEY.txt'), 'utf8').split('\n')[0], TEST_KEY);
  const places = { path: '/nonexistent/x.db', files: '/nonexistent/x.files', to, now: Date.UTC(2030, 0, 3), part: DB_PART };
  const c = tool.check(places);
  assert.deepEqual([c.error, c.badMark, c.badDb, c.bad, c.unread, c.newer, c.lacking, c.files], [null, false, false, 0, 0, 0, 0, 2]);
  assert.equal(tool.list(places).names.length, 1);
  const all = openAll(to, new Opener(), DB_PART);
  assert.deepEqual([...all.files.values()].map(String).sort(), ['', '試験用のファイル']);
  for (const db of all.dbs.values()) assert.ok(db.includes('試験用の件'));
  assert.ok(existsSync(to));
});

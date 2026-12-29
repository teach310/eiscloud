import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, linkSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, symlinkSync, truncateSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { after, test } from 'node:test';
import { DAY, Device, World } from './harness.ts';
import { type RustCloud, RustStore } from './rust-client.ts';
import { PART, TESTKIT } from './testkit.ts';

// Rust 版だけにある、写しを増やさないファイルのやりとり（client/src/folder.rs）の試験

const code = (c: string) => ({ code: c });
const TEXT = 'the quick brown fox jumps over the lazy dog'; // 部分6つ
const sha = (b: string) => createHash('sha256').update(b).digest('hex');
const hashOf = (t: string) => sha((t.match(new RegExp(`.{1,${PART}}`, 'gs')) ?? []).map(sha).join(''));

const temps = (dir: string) => readdirSync(dir).filter((n) => n.startsWith('.eiscloud-'));
/** 書きかけの記録 */
function saving(s: { dir: string }): unknown[] {
  const db = new DatabaseSync(join(s.dir, 'cloud.db'), { readOnly: true });
  const rows = db.prepare('SELECT temp FROM saving').all();
  db.close();
  return rows;
}
interface Side { d: Device; store: RustStore; dir: string; cloud: () => RustCloud; bodies: () => string[] }
async function side(w: World, person: string, keepFiles = false): Promise<Side> {
  const dir = w.file();
  const store = new RustStore({ dir });
  store.keepFiles = keepFiles;
  const d = await w.device(person, { store });
  const bodies = () => (existsSync(join(dir, 'bodies')) ? readdirSync(join(dir, 'bodies')) : []);
  return { d, store, dir, cloud: () => d.cloud as unknown as RustCloud, bodies };
}
async function two(keepFiles = false): Promise<{ w: World; a: Side; b: Side; g: string; out: string }> {
  const w = new World();
  const one = w.person('one', true);
  const [a, b] = [await side(w, one, keepFiles), await side(w, one, keepFiles)];
  const g = await a.d.create('things', 'private');
  await a.d.sync();
  const out = join(w.dir, 'out');
  mkdirSync(out);
  return { w, a, b, g, out };
}
function end(w: World, ...sides: Side[]): void {
  for (const s of sides) s.store.close();
  w.end();
}
const place = async (s: Side, text: string, name = 'copy'): Promise<string> => {
  const path = join(await s.cloud().staging(), name);
  writeFileSync(path, text);
  return path;
};
const use = (s: Side, g: string, item: string, id: string) => s.d.cloud.write((w) => w.put(g, item, item, [id]));
const missing = async (s: Side) => (await s.d.cloud.items('things')).map((i) => i.files![0]!.missing);
/** 件を送り、ファイルも送る */
async function send(s: Side): Promise<void> {
  await s.d.sync();
  assert.equal(await s.d.cloud.sendFiles(), 'ok');
}
/** 次の受け取りを、半分まで届いたところで切る。切る前に then を呼ぶ */
function cut(d: Device, then?: () => unknown): void {
  const { receive } = d.files;
  d.files.receive = async (...args) => {
    d.files.receive = receive;
    const { status, body } = await receive(...args);
    return { status, body: (async function* () {
      for await (const chunk of body!) {
        yield chunk;
        break;
      }
      await then?.();
      throw new Error('offline');
    })() };
  };
}

test('置いたファイルは、写しを作らずに渡せて、送り終えたら端末に残らない。別の端末は、置き場を通さずに受け取れる', async () => {
  const { w, a, b, g, out } = await two();
  const path = await place(a, TEXT);
  const { ino } = statSync(path);
  const added = await a.cloud().addPlaced(g, path);
  assert.deepEqual([added.size, added.hash, existsSync(path)], [TEXT.length, hashOf(TEXT), false]);
  assert.deepEqual(a.bodies().map((n) => statSync(join(a.dir, 'bodies', n)).ino), [ino]);
  assert.equal(statSync(join(a.dir, 'bodies', a.bodies()[0]!)).mode & 0o777, 0o600);
  await use(a, g, 'x', added.id);
  assert.deepEqual(await a.cloud().fileHashes('things', g), [[added.id, added.hash]]);
  // 開いているだけなら、まだ残る
  await a.d.reopen();
  assert.equal(a.bodies().length, 1);
  await send(a);
  assert.deepEqual([a.bodies(), a.store.rows('files')], [[], []]);

  await b.d.sync();
  const seen: number[] = [];
  const to = join(out, 'to');
  assert.deepEqual(await b.cloud().saveFile(g, added.id, to, undefined, (done) => seen.push(done)), added);
  assert.deepEqual([readFileSync(to, 'utf8'), seen.at(-1), b.bodies(), b.store.rows('files')], [TEXT, TEXT.length, [], []]);
  // 開いたものも残さない
  assert.equal(await (await b.d.cloud.openFile(g, added.id)).text(), TEXT);
  await b.d.sync();
  assert.deepEqual([b.bodies(), b.store.rows('files')], [[], []]);
  // 空のファイル
  const empty = await a.cloud().addPlaced(g, await place(a, ''));
  await use(a, g, 'empty', empty.id);
  await send(a);
  await b.d.sync();
  assert.deepEqual(await b.cloud().saveFile(g, empty.id, join(out, 'empty')), empty);
  assert.equal(statSync(join(out, 'empty')).size, 0);
  end(w, a, b);
});

test('ふつうのファイルでないものは、渡すのも、受け取る先にするのも断り、さわらない', async () => {
  const { w, a, b, g, out } = await two();
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'x', added.id);
  await send(a);
  await b.d.sync();
  const real = join(out, 'real');
  writeFileSync(real, 'mine', { mode: 0o644 });
  symlinkSync(real, join(out, 'link'));
  symlinkSync(join(out, 'nowhere'), join(out, 'dangling'));
  mkdirSync(join(out, 'dir'));
  writeFileSync(join(out, 'hard'), 'mine', { mode: 0o644 });
  linkSync(join(out, 'hard'), join(out, 'hard2'));
  for (const name of ['link', 'dangling', 'dir', 'hard']) {
    const before = lstatSync(join(out, name));
    await assert.rejects(b.cloud().saveFile(g, added.id, join(out, name)), code('invalid'), name);
    await assert.rejects(a.cloud().addPlaced(g, join(out, name)), code('invalid'), name);
    const now = lstatSync(join(out, name));
    assert.deepEqual([now.ino, now.mode, now.size], [before.ino, before.mode, before.size], name);
  }
  assert.deepEqual([readFileSync(real, 'utf8'), statSync(real).mode & 0o777, existsSync(join(out, 'nowhere'))], ['mine', 0o644, false]);
  // だめなら、渡したものは元の場所に残る
  await assert.rejects(a.cloud().addPlaced('f'.repeat(32), real), code('not_found'));
  await assert.rejects(a.cloud().addPlaced(g, join(out, 'none')), code('local'));
  assert.equal(readFileSync(real, 'utf8'), 'mine');
  assert.deepEqual([a.bodies(), a.store.rows('files')], [[], []]);
  // 置き場の中のものも渡せない
  mkdirSync(join(a.dir, 'bodies'), { recursive: true });
  writeFileSync(join(a.dir, 'bodies', 'mine'), 'mine');
  await assert.rejects(a.cloud().addPlaced(g, join(a.dir, 'bodies', 'mine')), code('invalid'));
  assert.equal(readFileSync(join(a.dir, 'bodies', 'mine'), 'utf8'), 'mine');
  end(w, a, b);
});

test('受け取りの途中で切れても、強制終了しても、続きから受け取る。終わるまで to は作らない。途中のものが変わっていたら、渡さずに消す', async () => {
  const { w, a, b, g, out } = await two();
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'x', added.id);
  await send(a);
  await b.d.sync();
  const to = join(out, 'to');
  const from: number[] = [];
  const { receive } = b.d.files;
  const watch = () => {
    b.d.files.receive = (key, file, at, signal) => (from.push(at), receive(key, file, at, signal));
  };
  /** 途中まで受け取って、切れる */
  const half = async () => {
    cut(b.d);
    await assert.rejects(b.cloud().saveFile(g, added.id, to), code('offline'));
    assert.ok(!existsSync(to));
    return join(out, temps(out)[0]!);
  };
  for (const how of ['切れる', '落ちる']) {
    from.length = 0;
    watch();
    if (how === '切れる') await half();
    else {
      const { promise, resolve } = Promise.withResolvers<void>();
      cut(b.d, () => (resolve(), new Promise(() => {})));
      void b.cloud().saveFile(g, added.id, to);
      await promise;
      await b.d.reopen();
      watch();
    }
    assert.ok(!existsSync(to));
    const there = statSync(join(out, temps(out)[0]!)).size;
    assert.ok(there >= PART && there < TEXT.length, String(there));
    assert.deepEqual(await b.cloud().saveFile(g, added.id, to), added, how);
    assert.deepEqual(from, [0, there - (there % PART)], how);
    assert.deepEqual([readFileSync(to, 'utf8'), temps(out), statSync(to).nlink, saving(b)], [TEXT, [], 1, []]);
    rmSync(to);
  }
  for (const [name, text] of [['短い', 'THE QUICK'], ['同じ大きさ', TEXT.toUpperCase()]] as const) {
    writeFileSync(await half(), text);
    await assert.rejects(b.cloud().saveFile(g, added.id, to), code('server'), name);
    assert.deepEqual([existsSync(to), temps(out)], [false, []], name);
    assert.equal((await b.cloud().saveFile(g, added.id, to)).hash, added.hash);
    rmSync(to);
  }
  // 大きすぎるものは、はじめから
  writeFileSync(await half(), TEXT + TEXT);
  assert.equal((await b.cloud().saveFile(g, added.id, to)).hash, added.hash);
  assert.equal(readFileSync(to, 'utf8'), TEXT);
  assert.deepEqual([b.bodies(), temps(out)], [[], []]);
  end(w, a, b);
});

test('受け取っている間にまとまりが見えなくなったら、途中まででも渡さない。端末にあるものは、通信せずに写す', async () => {
  const { w, a, g, out } = await two();
  const c = await side(w, w.person('two'), true);
  await a.d.share(g, 'family');
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  // まだ送っていないものも、写せる
  assert.deepEqual(await a.cloud().saveFile(g, added.id, join(out, 'mine')), added);
  assert.equal(readFileSync(join(out, 'mine'), 'utf8'), TEXT);
  await use(a, g, 'x', added.id);
  await send(a);
  await c.d.sync();
  await c.d.cloud.openFile(g, added.id);
  c.d.offline = true;
  assert.deepEqual(await c.cloud().saveFile(g, added.id, join(out, 'copied')), added);
  assert.equal(readFileSync(join(out, 'copied'), 'utf8'), TEXT);
  c.d.offline = false;

  const second = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'y', second.id);
  await send(a);
  await c.d.sync();
  cut(c.d, async () => {
    await a.d.share(g, 'private');
    await a.d.sync();
    await c.d.sync();
  });
  await assert.rejects(c.cloud().saveFile(g, second.id, join(out, 'gone')), code('not_found'));
  assert.ok(!existsSync(join(out, 'gone')));
  await assert.rejects(c.cloud().saveFile(g, second.id, join(out, 'gone')));
  assert.ok(!existsSync(join(out, 'gone')));
  end(w, a, c);
});

test('渡したあとに、開いたままのものが中身を書き換えたら、送らずに止まるか、サーバーが断る。違う中身を、件と一緒に見せない', async () => {
  const { w, a, b, g, out } = await two();
  const body = () => join(a.dir, 'bodies', a.bodies()[0]!);
  const other = TEXT.replace('quick', 'QUICK').replace('lazy', 'LAZY');
  for (const when of ['送る前', '途中まで送ったあと', '全部送って、終える前']) {
    const added = await a.cloud().addPlaced(g, await place(a, TEXT));
    await use(a, g, 'x', added.id);
    const { send: real } = a.d.files;
    let n = 0;
    if (when === '送る前') writeFileSync(body(), other);
    else {
      a.d.files.send = async (...args) => {
        const reply = await real(...args);
        if (++n === (when === '途中まで送ったあと' ? 1 : 6)) writeFileSync(body(), other);
        return reply;
      };
    }
    await a.d.cloud.sendFiles();
    a.d.files.send = real;
    await b.d.sync();
    if (when === '全部送って、終える前') {
      // 送り終えたのは、はじめの中身
      assert.equal(await b.cloud().saveFile(g, added.id, join(out, 'to')).then((r) => r.hash), added.hash);
      assert.equal(readFileSync(join(out, 'to'), 'utf8'), TEXT);
      continue;
    }
    assert.deepEqual((await a.d.cloud.files()).map((f) => [f.id, f.error]), [[added.id, 'changed']], when);
    assert.deepEqual(await b.d.view(), {}, when);
    // 繰り返さない。取りやめて、足し直せる
    a.d.files.send = () => assert.fail('また送った');
    await a.d.cloud.sendFiles();
    a.d.files.send = real;
    assert.equal(await a.d.cloud.stopFile(g, added.id), true);
    assert.deepEqual([await a.d.cloud.pendingCount(), a.bodies()], [0, []], when);
  }
  // 大きさが変わったら、使う件は「送れなかった分」に入る
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'short', added.id);
  truncateSync(body(), 10);
  await a.d.cloud.sendFiles();
  assert.deepEqual((await a.d.cloud.held()).map((h) => h.id), ['short']);
  await b.d.sync();
  assert.deepEqual(Object.keys(await b.d.view()), [`${g}/x`]);
  end(w, a, b);
});

test('端末に残さない動きでも、使う件が入るまでは中身を持つ。サーバーが控えに戻って失われたら、同じ ID のまま渡し直せる', async () => {
  const { w, a, b, g, out } = await two();
  const saved = w.backup();
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'x', added.id);
  // 預けたところで、件を送る前に切れる
  const { onArrive } = a.d;
  a.d.onArrive = async (path) => {
    if (path === '/v1/sync') throw new Error('offline');
    return () => {};
  };
  await a.d.cloud.sendFiles();
  a.d.onArrive = onArrive;
  assert.equal(a.bodies().length, 1);
  await a.d.reopen();
  assert.equal(a.bodies().length, 1);
  const lose = () => {
    const files = join(w.dir, 'files/whole');
    for (const name of readdirSync(files)) rmSync(join(files, name));
    w.restore(saved);
  };
  lose();
  await send(a);
  await a.d.sync();
  assert.deepEqual([await missing(a), a.bodies()], [[false], []]);

  // 送り終えて、端末から消えたあと
  lose();
  await a.d.sync();
  await b.d.sync();
  assert.deepEqual([await missing(a), await missing(b)], [[true], [true]]);
  await assert.rejects(b.cloud().saveFile(g, added.id, join(out, 'to')), code('no_file'));
  const path = await place(b, 'other');
  await assert.rejects(b.cloud().giveFile(g, added.id, path), code('changed'));
  await assert.rejects(b.cloud().giveFile(g, 'f'.repeat(32), path), code('no_file'));
  assert.equal(readFileSync(path, 'utf8'), 'other');
  writeFileSync(path, TEXT);
  const vers = await a.cloud().states(g);
  assert.equal(await b.cloud().giveFile(g, added.id, path), true);
  assert.ok(!existsSync(path));
  const again = await place(b, TEXT, 'again');
  assert.equal(await b.cloud().giveFile(g, added.id, again), false, 'もう送るところ');
  await send(b);
  await a.d.sync();
  await b.d.sync();
  assert.deepEqual([await missing(a), await missing(b), b.bodies()], [[false], [false], []]);
  assert.equal(await b.cloud().giveFile(g, added.id, again), false, 'もうある');
  assert.ok(existsSync(again));
  assert.deepEqual(await a.cloud().states(g), vers, '件の版は変わらない');
  assert.equal((await a.cloud().saveFile(g, added.id, join(out, 'to'))).hash, added.hash);
  end(w, a, b);
});

const children = new Set<ReturnType<typeof spawn>>();
after(() => children.forEach((c) => c.kill('SIGKILL')));
/** 別のプロセスで開き、写しを作る所にファイルを置かせる */
function other(dir: string): { path: Promise<string>; kill: () => Promise<void>; finish: () => Promise<string> } {
  const child = spawn(join(TESTKIT, '../eiscloud-writes'), [dir, 'staging'], { stdio: ['pipe', 'pipe', 'inherit'] });
  children.add(child);
  let out = '';
  const began = Promise.withResolvers<string>();
  child.stdout.on('data', (b: Buffer) => {
    out += b.toString();
    if (out.includes('\n')) began.resolve(out.split('\n')[0]!);
  });
  const ended = new Promise<void>((done) => child.on('close', () => (children.delete(child), began.reject(new Error('出さずに終わった')), done())));
  return {
    path: began.promise,
    kill: () => (child.kill('SIGKILL'), ended),
    finish: async () => (child.stdin.end(), await ended, out.trim().split('\n')[1]!),
  };
}

test('写しを作る所は、開いた人ごとに別で、使っている間は消えない。強制終了したものは、次に開いたときに消える', async () => {
  const { w, a, b, g } = await two();
  const mine = await place(a, 'mine');
  const [left, killed] = [other(a.dir), other(a.dir)];
  const [kept, gone] = [await left.path, await killed.path];
  assert.equal(new Set([kept, gone, join(mine, '..')]).size, 3);
  await killed.kill();
  const again = new RustStore({ dir: a.dir });
  const d = new Device(w, a.d.person, { store: again });
  await d.reopen();
  assert.deepEqual([existsSync(gone), existsSync(kept), readFileSync(mine, 'utf8')], [false, true, 'mine']);
  // 自分が2度開いても同じ所
  assert.equal(await a.cloud().staging(), join(mine, '..'));
  await a.cloud().addPlaced(g, mine);
  assert.equal(await left.finish(), 'true');
  // 全部消すときは、作りかけの写しも消す
  const copy = await place(a, 'SECRET');
  await a.d.cloud.forget();
  assert.ok(!existsSync(copy));
  d.cloud.close();
  again.close();
  end(w, a, b);
});

test('いくつものプロセスが同時に開いて片づけても、使っている人のフォルダは消えない', async () => {
  const { w, a, b } = await two();
  for (let round = 0; round < 15; round++) {
    const all = Array.from({ length: 8 }, () => other(a.dir));
    await Promise.all(all.map((o) => o.path));
    const [die, stay] = [all.slice(0, 3), all.slice(3)];
    await Promise.all(die.map((o) => o.kill()));
    const late = Array.from({ length: 4 }, () => other(a.dir));
    await Promise.all(late.map((o) => o.path));
    assert.deepEqual([...new Set(await Promise.all([...stay, ...late].map((o) => o.finish())))], ['true']);
  }
  await a.d.reopen();
  assert.deepEqual(readdirSync(join(a.dir, 'staging')).filter((n) => n !== 'lock'), []);
  end(w, a, b);
});

test('件と消した印を、版と一緒に全部渡す', async () => {
  const { w, a, b, g } = await two();
  const x = await a.d.put(g, 'x', 1);
  await a.d.put(g, 'y', 2);
  await a.d.sync();
  await b.d.sync();
  await b.d.remove(g, 'y');
  const z = await b.d.put(g, 'z', 3);
  const want = [['x', x], ['y', null], ['z', z]];
  const states = async (s: Side) => {
    const got = await s.cloud().states(g);
    return [got.whole, got.states.sort()];
  };
  assert.deepEqual(await states(b), [true, want]);
  await b.d.sync();
  await a.d.sync();
  assert.deepEqual(await states(a), [true, want]);
  end(w, a, b);
});

/** 同じ記録を使う、別の Cloud */
async function beside(w: World, s: Side): Promise<Side> {
  const store = new RustStore({ dir: s.dir });
  store.keepFiles = s.store.keepFiles;
  const d = new Device(w, s.d.person, { store });
  await d.reopen();
  return { ...s, d, store, cloud: () => d.cloud as unknown as RustCloud };
}
/** 読み書きが1つ終わるたびに when を見て、はじめて当てはまったところで、then を割り込ませる */
function between(s: Side, when: () => boolean, then: () => unknown): { done: boolean } {
  const state = { done: false };
  s.cloud().pause(async () => {
    if (state.done || !when()) return;
    state.done = true;
    await then();
  });
  return state;
}

test('渡す途中で、別の Cloud が登録し直しても、ファイルは元の場所に戻る。全部消したのなら、どこにも残らない', async () => {
  const { w, a, b, g } = await two();
  const other = await beside(w, a);
  const path = await place(a, TEXT);
  const moved = between(a, () => !existsSync(path), () => other.d.register());
  await assert.rejects(a.cloud().addPlaced(g, path), code('unregistered'));
  assert.deepEqual([moved.done, readFileSync(path, 'utf8'), a.bodies(), a.store.rows('files')], [true, TEXT, [], []]);
  await a.d.reopen();
  const forgot = between(a, () => !existsSync(path), () => other.d.cloud.forget());
  await assert.rejects(a.cloud().addPlaced(g, path), code('unregistered'));
  assert.deepEqual([forgot.done, existsSync(path), a.bodies(), a.store.rows('files')], [true, false, [], []]);
  assert.ok(!existsSync(join(a.dir, 'left')));
  end(w, a, b, other);
});

/** 持ち主の a が家族にしたまとまりを、別の人の c が見ている */
async function family() {
  const t = await two();
  await t.a.d.share(t.g, 'family');
  await t.a.d.sync();
  const c = await side(t.w, t.w.person('two'));
  await c.d.sync();
  const c2 = await beside(t.w, c);
  const hide = async () => {
    await t.a.d.share(t.g, 'private');
    await t.a.d.sync();
    await c2.d.sync();
  };
  return { ...t, c, c2, hide };
}
/** サーバーが控えに戻って、ファイルの中身を失う */
function lose(w: World, saved: string): void {
  const files = join(w.dir, 'files/whole');
  for (const name of readdirSync(files)) rmSync(join(files, name));
  w.restore(saved);
}

test('渡す途中で、まとまりが見えなくなったら、足さずに元の場所に戻す', async () => {
  const { w, a, b, g, c, c2, hide } = await family();
  const path = await place(c, TEXT);
  const moved = between(c, () => !existsSync(path), hide);
  await assert.rejects(c.cloud().addPlaced(g, path), code('not_found'));
  assert.deepEqual([moved.done, readFileSync(path, 'utf8'), c.bodies(), c.store.rows('files')], [true, TEXT, [], []]);
  end(w, a, b, c, c2);
});

test('送り直しで渡す途中で、まとまりが見えなくなっても、ファイルは元の場所に残る', async () => {
  const { w, a, b, g, c, c2, hide } = await family();
  const saved = w.backup();
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'x', added.id);
  await send(a);
  lose(w, saved);
  await a.d.sync();
  await c.d.sync();
  const path = await place(c, TEXT);
  const moved = between(c, () => !existsSync(path), hide);
  await assert.rejects(c.cloud().giveFile(g, added.id, path), code('not_found'));
  assert.deepEqual([moved.done, readFileSync(path, 'utf8'), c.bodies(), c.store.rows('files')], [true, TEXT, [], []]);
  end(w, a, b, c, c2);
});

test('戻す先に新しいファイルがあるか、フォルダがなければ、上書きせず、消さずに、残っている場所を返す。全部消すまで残る', async () => {
  const { w, a, b, g } = await two();
  const other = await beside(w, a);
  const kept: string[] = [];
  for (const how of ['新しいファイル', 'フォルダがない']) {
    const folder = join(await a.cloud().staging(), 'sub');
    mkdirSync(folder, { recursive: true });
    const path = join(folder, 'copy');
    writeFileSync(path, TEXT);
    between(a, () => !existsSync(path), async () => {
      await other.d.register();
      if (how === '新しいファイル') writeFileSync(path, 'new');
      else rmSync(folder, { recursive: true });
    });
    const failed = await a.cloud().addPlaced(g, path).then(() => assert.fail(how), (e: { code: string; left: string }) => e);
    assert.deepEqual([failed.code, readFileSync(failed.left, 'utf8')], ['unregistered', TEXT], how);
    if (how === '新しいファイル') assert.equal(readFileSync(path, 'utf8'), 'new');
    kept.push(failed.left);
    await a.d.reopen();
    rmSync(folder, { recursive: true, force: true });
  }
  w.now += 8 * DAY;
  await a.d.reopen();
  assert.deepEqual(kept.map((p) => readFileSync(p, 'utf8')), [TEXT, TEXT]);
  await a.d.cloud.forget();
  assert.deepEqual(kept.map((p) => existsSync(p)), [false, false]);
  end(w, a, b, other);
});

test('送り直しが途中で終わったら、もう一度渡せる。まだ動いていれば busy', async () => {
  const { w, a, b, g } = await two(true);
  const saved = w.backup();
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'x', added.id);
  await send(a);
  await b.d.sync();
  lose(w, saved);
  // a の端末にあるものは捨てて、中身を持たない別の端末から送り直す
  await a.d.cloud.forget();
  await b.d.sync();
  const other = await beside(w, b);
  const path = await place(b, TEXT);
  const { promise, resolve } = Promise.withResolvers<void>();
  between(b, () => !existsSync(path), () => (resolve(), new Promise(() => {})));
  void b.cloud().giveFile(g, added.id, path);
  await promise;
  const again = await place(other, TEXT, 'again');
  await assert.rejects(other.cloud().giveFile(g, added.id, again), code('busy'));
  assert.ok(existsSync(again));
  // 強制終了
  await b.d.reopen();
  assert.equal(await other.cloud().giveFile(g, added.id, again), true);
  await send(other);
  await b.d.sync();
  assert.deepEqual([await missing(b), b.bodies().length], [[false], 1]);
  end(w, a, b, other);
});

test('送り直しの途中で、ほかの端末が先に送り、それを開いても、渡したファイルは失われない', async () => {
  const { w, a, b, g } = await two();
  const saved = w.backup();
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'x', added.id);
  await send(a);
  await b.d.sync();
  lose(w, saved);
  await a.d.sync();
  await b.d.sync();
  const other = await beside(w, b);
  const path = await place(b, TEXT);
  const moved = between(b, () => !existsSync(path), async () => {
    assert.equal(await a.cloud().giveFile(g, added.id, await place(a, TEXT)), true);
    await send(a);
    await other.d.sync();
    assert.equal(await (await other.d.cloud.openFile(g, added.id)).text(), TEXT);
  });
  assert.equal(await b.cloud().giveFile(g, added.id, path), true);
  assert.ok(moved.done);
  assert.equal(b.store.rows('files').length, 1);
  assert.equal(b.bodies().length, 1);
  end(w, a, b, other);
});

test('ハッシュを計算している間に、ファイルが別のものに替わったら、足さずに、そのまま戻す', async () => {
  const { w, a, b, g } = await two();
  const path = await place(a, TEXT);
  between(a, () => true, () => {
    writeFileSync(`${path}.new`, 'other');
    renameSync(`${path}.new`, path);
  });
  await assert.rejects(a.cloud().addPlaced(g, path), code('changed'));
  assert.deepEqual([readFileSync(path, 'utf8'), a.bodies(), a.store.rows('files')], ['other', [], []]);
  end(w, a, b);
});

/** 別の端末が受け取れる、ファイルが1つある */
async function sent() {
  const t = await two();
  const added = await t.a.cloud().addPlaced(t.g, await place(t.a, TEXT));
  await use(t.a, t.g, 'x', added.id);
  await send(t.a);
  await t.b.d.sync();
  return { ...t, added, to: join(t.out, 'to') };
}

test('to に何かあれば、つながっていてもいなくても、通信せずに断り、1バイトも変えない', async () => {
  const { w, a, b, g, added, to } = await sent();
  b.d.files.receive = () => assert.fail('受け取った');
  for (const offline of [false, true]) {
    b.d.offline = offline;
    for (const text of ['short', TEXT + TEXT, TEXT.toUpperCase(), TEXT, '']) {
      writeFileSync(to, text);
      await assert.rejects(b.cloud().saveFile(g, added.id, to), code('invalid'), text);
      assert.equal(readFileSync(to, 'utf8'), text);
      rmSync(to);
    }
    symlinkSync(join(to, 'nowhere'), to);
    await assert.rejects(b.cloud().saveFile(g, added.id, to), code('invalid'));
    assert.ok(lstatSync(to).isSymbolicLink());
    rmSync(to);
  }
  assert.deepEqual([temps(join(to, '..')), saving(b)], [[], []]);
  end(w, a, b);
});

test('同じ to に同時に2回頼むと、あとは busy。終わる直前に to にできたファイルは残り、名前を付ける前後で落ちても変わらない', async () => {
  const { w, a, b, g, out, added, to } = await sent();
  const other = await beside(w, b);
  const { receive } = b.d.files;
  b.d.files.receive = async (...args) => {
    const got = await receive(...args);
    return { status: got.status, body: (async function* () {
      yield* got.body!;
      await assert.rejects(other.cloud().saveFile(g, added.id, to), code('busy'));
      writeFileSync(to, 'mine');
    })() };
  };
  await assert.rejects(b.cloud().saveFile(g, added.id, to), code('invalid'));
  b.d.files.receive = () => assert.fail('また受け取った');
  const [temp] = temps(out);
  assert.deepEqual([readFileSync(to, 'utf8'), readFileSync(join(out, temp!), 'utf8')], ['mine', TEXT]);
  // どけると、受け取り直さずに、名前だけを付ける
  rmSync(to);
  assert.deepEqual(await b.cloud().saveFile(g, added.id, to), added);
  assert.deepEqual([readFileSync(to, 'utf8'), temps(out), statSync(to).nlink], [TEXT, [], 1]);

  // 名前を付けたあと、書きかけの名前を消す前に落ちたのと、同じ姿を作る
  rmSync(to);
  b.d.files.receive = receive;
  between(b, () => temps(out).length > 0 && statSync(join(out, temps(out)[0]!)).size === TEXT.length, () => writeFileSync(to, 'mine'));
  await assert.rejects(b.cloud().saveFile(g, added.id, to), code('invalid'));
  rmSync(to);
  linkSync(join(out, temps(out)[0]!), to);
  await b.d.reopen();
  assert.deepEqual([temps(out), statSync(to).nlink, readFileSync(to, 'utf8'), saving(b)], [[], 1, TEXT, []]);
  assert.equal((await b.cloud().addPlaced(g, to)).hash, added.hash);
  end(w, a, b, other);
});

test('続きから使われない書きかけは、7日たって開いたときと、全部消すときに消える。記録にない名前は消さない', async () => {
  const { w, a, b, g, out, added, to } = await sent();
  const stranger = join(out, `.eiscloud-${'0'.repeat(32)}`);
  writeFileSync(stranger, 'not ours');
  const half = async () => {
    cut(b.d);
    await assert.rejects(b.cloud().saveFile(g, added.id, to), code('offline'));
    assert.equal(temps(out).length, 2);
  };
  await half();
  w.now += 6 * DAY;
  await b.d.reopen();
  assert.equal(temps(out).length, 2);
  w.now += 2 * DAY;
  await b.d.reopen();
  assert.deepEqual([temps(out).length, saving(b)], [1, []]);
  await half();
  await b.d.cloud.forget();
  assert.deepEqual([temps(out).length, readFileSync(stranger, 'utf8'), saving(b)], [1, 'not ours', []]);
  end(w, a, b);
});

test('置き場の staging がリンクなら、リンク先にさわらない。自分で付けた形でない名前のフォルダは消さない', async () => {
  const { w, a, b, out } = await two();
  mkdirSync(join(out, 'photos'));
  mkdirSync(join(out, 'f'.repeat(32)));
  symlinkSync(out, join(a.dir, 'staging'));
  await a.d.reopen();
  await assert.rejects(a.cloud().staging(), code('local'));
  assert.deepEqual(readdirSync(out).sort(), ['f'.repeat(32), 'photos']);
  rmSync(join(a.dir, 'staging'));
  mkdirSync(join(a.dir, 'staging', 'photos'), { recursive: true });
  await a.d.reopen();
  assert.ok(existsSync(join(a.dir, 'staging', 'photos')));
  end(w, a, b);
});

test('全部消すと、終わったほかの Cloud が作った写しも消える', async () => {
  const { w, a, b } = await two();
  const left = other(a.dir);
  const gone = await left.path;
  writeFileSync(join(gone, 'copy'), 'SECRET');
  await left.kill();
  await a.d.cloud.forget();
  assert.ok(!existsSync(gone));
  end(w, a, b);
});

test('まとまりが見えないか、受け取っている途中なら、全部そろっているとは言わない', async () => {
  const { w, a, b, g, c, c2, hide } = await family();
  assert.equal((await c.cloud().states(g)).whole, true);
  await hide();
  assert.deepEqual(await c.cloud().states(g), { whole: false, states: [] });
  end(w, a, b, c, c2);
});

/** 家族の c が、サーバーが失った中身を渡し直して、まだ送っていない */
async function given() {
  const t = await family();
  const { w, a, g, c, hide } = t;
  const saved = w.backup();
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'x', added.id);
  await send(a);
  await c.d.sync();
  lose(w, saved);
  await a.d.sync();
  await c.d.sync();
  assert.equal(await c.cloud().giveFile(g, added.id, await place(c, TEXT)), true);
  const show = async () => {
    await a.d.share(g, 'family');
    await a.d.sync();
    await c.d.sync();
  };
  /** 開き直して、残っている行と中身の数 */
  const left = async () => {
    await c.d.reopen();
    return [c.store.rows('files').length, c.bodies().length];
  };
  return { ...t, added, show, left, hide: async () => (await hide(), await c.d.sync()) };
}

test('渡し直した中身は、送る前にまとまりが見えなくなっても残り、また見えたら送る', async () => {
  const { w, a, b, g, out, c, c2, added, hide, show, left } = await given();
  await hide();
  // 送ろうとしても断られるだけで、消さない
  await c.d.cloud.sendFiles();
  assert.deepEqual(await left(), [1, 1]);
  await show();
  assert.equal(await c.d.cloud.sendFiles(), 'ok');
  assert.deepEqual(await left(), [0, 0]);
  await a.d.sync();
  assert.deepEqual(await missing(a), [false]);
  assert.equal((await a.cloud().saveFile(g, added.id, join(out, 'to'))).hash, added.hash);
  assert.equal(readFileSync(join(out, 'to'), 'utf8'), TEXT);
  end(w, a, b, c, c2);
});

test('渡し直した中身は、見えなくなってから7日たつと消える。渡してからの日数では数えない', async () => {
  const { w, a, b, c, c2, hide, left } = await given();
  w.now += 8 * DAY;
  assert.deepEqual(await left(), [1, 1]);
  await hide();
  assert.deepEqual(await left(), [1, 1]);
  w.now += 6 * DAY;
  assert.deepEqual(await left(), [1, 1]);
  w.now += 2 * DAY;
  assert.deepEqual(await left(), [0, 0]);
  end(w, a, b, c, c2);
});

test('途中で一度また見えたら、7日は数え直す', async () => {
  const { w, a, b, c, c2, hide, show, left } = await given();
  await hide();
  w.now += 6 * DAY;
  await show();
  await hide();
  w.now += 6 * DAY;
  assert.deepEqual(await left(), [1, 1]);
  w.now += 2 * DAY;
  assert.deepEqual(await left(), [0, 0]);
  end(w, a, b, c, c2);
});

test('受け取っただけのものを送り直している途中なら、まとまりが見えなくなったら消す', async () => {
  const { w, a, b, g, c, c2, hide } = await family();
  c.store.keepFiles = true;
  await c.d.reopen();
  const saved = w.backup();
  const added = await a.cloud().addPlaced(g, await place(a, TEXT));
  await use(a, g, 'x', added.id);
  await send(a);
  await c.d.sync();
  await c.d.cloud.openFile(g, added.id);
  lose(w, saved);
  await a.d.sync();
  await c.d.sync();
  assert.deepEqual(c.store.rows('files').map((f) => [f['state'], f['resend']]), [['unsent', true]]);
  await hide();
  await c.d.sync();
  // 控えから戻したあとなので、画面からは外し、送り終えたら消す
  assert.deepEqual(c.store.rows('files').map((f) => f['gone']), [true]);
  assert.equal(await c.d.cloud.sendFiles(), 'ok');
  assert.deepEqual([c.store.rows('files'), c.bodies()], [[], []]);
  end(w, a, b, c, c2);
});

test('そろった書きかけが書き換わっていたら、名前を付けずに、受け取り直す', async () => {
  const { w, a, b, g, out, added, to } = await sent();
  const { receive } = b.d.files;
  b.d.files.receive = async (...args) => {
    const got = await receive(...args);
    return { status: got.status, body: (async function* () {
      yield* got.body!;
      writeFileSync(to, 'mine');
    })() };
  };
  // 名前を付ける所だけが失敗して、そろった印の付いた書きかけが残る
  await assert.rejects(b.cloud().saveFile(g, added.id, to), code('invalid'));
  b.d.files.receive = receive;
  rmSync(to);
  writeFileSync(join(out, temps(out)[0]!), TEXT.toUpperCase());
  b.d.offline = true;
  await assert.rejects(b.cloud().saveFile(g, added.id, to), code('offline'));
  assert.ok(!existsSync(to));
  b.d.offline = false;
  assert.deepEqual(await b.cloud().saveFile(g, added.id, to), added);
  assert.deepEqual([readFileSync(to, 'utf8'), added.hash, temps(out), saving(b)], [TEXT, hashOf(TEXT), [], []]);
  end(w, a, b);
});

test('渡し直した中身を「送れなかった分」が使う間は、7日たっても消さない。捨てたあとに開くと消える', async () => {
  const { w, a, b, g, c, c2, added, hide, left } = await given();
  await c.d.cloud.write((t) => t.put(g, 'x', 'edited', [added.id]));
  await hide();
  // ファイルが断られたあとで、書き込みも断られる
  await c.d.cloud.sendFiles();
  await c.d.sync();
  const held = await c.d.cloud.held();
  assert.deepEqual(held.map((h) => [h.id, h.reason]), [['x', 'not_found']]);
  w.now += 8 * DAY;
  assert.deepEqual(await left(), [1, 1]);
  await c.d.cloud.discardHeld(held[0]!.k);
  assert.deepEqual(await left(), [0, 0]);
  end(w, a, b, c, c2);
});

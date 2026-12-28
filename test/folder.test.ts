import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, linkSync, lstatSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, symlinkSync, truncateSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { Device, World } from './harness.ts';
import { type RustCloud, RustStore } from './rust-client.ts';
import { PART, TESTKIT } from './testkit.ts';

// Rust 版だけにある、写しを増やさないファイルのやりとり（client/src/folder.rs）の試験

const code = (c: string) => ({ code: c });
const TEXT = 'the quick brown fox jumps over the lazy dog'; // 部分6つ
const sha = (b: string) => createHash('sha256').update(b).digest('hex');
const hashOf = (t: string) => sha((t.match(new RegExp(`.{1,${PART}}`, 'gs')) ?? []).map(sha).join(''));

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
  end(w, a, b);
});

test('受け取りの途中で切れても、強制終了しても、同じ場所に続きから受け取る。途中のものが変わっていたら、渡さずに消す', async () => {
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
  for (const how of ['切れる', '落ちる']) {
    from.length = 0;
    watch();
    if (how === '切れる') {
      cut(b.d);
      await assert.rejects(b.cloud().saveFile(g, added.id, to), code('offline'));
    } else {
      const { promise, resolve } = Promise.withResolvers<void>();
      cut(b.d, () => (resolve(), new Promise(() => {})));
      void b.cloud().saveFile(g, added.id, to);
      await promise;
      await b.d.reopen();
      watch();
    }
    const there = statSync(to).size;
    assert.ok(there >= PART && there < TEXT.length, String(there));
    assert.deepEqual(await b.cloud().saveFile(g, added.id, to), added, how);
    assert.deepEqual(from, [0, there - (there % PART)], how);
    assert.equal(readFileSync(to, 'utf8'), TEXT);
    // 全部あれば、もう受け取らない
    from.length = 0;
    await b.cloud().saveFile(g, added.id, to);
    assert.deepEqual(from, []);
    rmSync(to);
  }
  for (const [name, text] of [['短い', 'THE QUICK'], ['同じ大きさ', TEXT.toUpperCase()]] as const) {
    writeFileSync(to, text);
    await assert.rejects(b.cloud().saveFile(g, added.id, to), code('server'), name);
    assert.ok(!existsSync(to), name);
    assert.equal((await b.cloud().saveFile(g, added.id, to)).hash, added.hash);
    rmSync(to);
  }
  // 大きすぎるものは、はじめから
  writeFileSync(to, TEXT + TEXT);
  assert.equal((await b.cloud().saveFile(g, added.id, to)).hash, added.hash);
  assert.equal(readFileSync(to, 'utf8'), TEXT);
  assert.deepEqual(b.bodies(), []);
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
  assert.deepEqual((await b.cloud().states(g)).sort(), want);
  await b.d.sync();
  await a.d.sync();
  assert.deepEqual((await a.cloud().states(g)).sort(), want);
  end(w, a, b);
});

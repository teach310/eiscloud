import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer, request } from 'node:http';
import type { AddressInfo } from 'node:net';
import { stripTypeScriptTypes } from 'node:module';
import { tmpdir } from 'node:os';
import { join, normalize } from 'node:path';
import { test } from 'node:test';
import { type BrowserType, type Page, chromium, webkit } from 'playwright-core';
import type { Cloud, CloudOptions } from '../src/client/index.ts';
import { LIMITS } from '../src/shared/protocol.ts';
import { cli, kill, serve, side } from './process.ts';

const SRC = join(import.meta.dirname, '../src');
declare global {
  var cloud: Cloud;
  var openCloud: (o?: CloudOptions) => Promise<void>;
  /** 決まった並びの中身を作る */
  var makeBytes: (size: number) => Blob;
  var digest: (b: Blob) => Promise<string>;
}
const PAGE = `<!doctype html><script type="module">
import { Cloud } from '/src/client/index.ts';
import { sha256 } from '/src/client/sha256.ts';
globalThis.openCloud = async (o) => { globalThis.cloud = await Cloud.open(o); };
globalThis.makeBytes = (size) => {
  const a = new Uint32Array(size / 4);
  for (let i = 0, x = 1; i < a.length; i++) a[i] = x = (Math.imul(x, 1664525) + 1013904223) >>> 0;
  return new Blob([a]);
};
globalThis.digest = async (b) => sha256(new Uint8Array(await b.arrayBuffer()));
await openCloud();
globalThis.ready = true;
</script>`;

/** 試験用のページと、クラウドの窓口を、同じ場所から出す */
async function site(host: string) {
  const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
  const file = join(dir, 'x.db');
  const person = cli(file, 'person', 'add', 'one', '--admin');
  const { child, port } = await serve(file, 0, { EISCLOUD_FREE_GB: '0' });
  /** 届いて、預かったと返した部分の番号 */
  const parts: number[] = [];
  let cut = false; // 受け取ったあと、返事を返さずに切る
  const server = createServer((req, res) => {
    const path = req.url ?? '/';
    if (path.startsWith('/v1/')) {
      const { method, headers } = req;
      const to = request({ host: '127.0.0.1', port, path, method, headers }, (reply) => {
        if (cut) return void req.socket.destroy();
        if (path === '/v1/files/part' && reply.statusCode === 200) parts.push(Number(headers['x-part']));
        res.writeHead(reply.statusCode!, reply.headers);
        // 途中で閉じられるように、部分の返事は少し遅らせる
        setTimeout(() => reply.pipe(res), path === '/v1/files/part' ? 200 : 0);
      });
      to.on('error', () => req.socket.destroy());
      return void req.pipe(to);
    }
    if (path === '/') return void res.writeHead(200, { 'content-type': 'text/html' }).end(PAGE);
    if (path.startsWith('/src/') && normalize(path) === path && path.endsWith('.ts')) {
      const js = stripTypeScriptTypes(readFileSync(join(SRC, path.slice(5)), 'utf8'));
      return void res.writeHead(200, { 'content-type': 'text/javascript' }).end(js);
    }
    res.writeHead(404).end();
  });
  await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
  return {
    db: side(file), newCode: (who = person) => cli(file, 'code', who), addPerson: (name: string) => cli(file, 'person', 'add', name), url: `http://${host}:${(server.address() as AddressInfo).port}/`,
    parts, setCut: (v: boolean) => (cut = v),
    close: async () => {
      server.closeAllConnections();
      server.close();
      await kill(child, 'SIGTERM');
      rmSync(dir, { recursive: true, force: true });
    },
  };
}
const ready = (page: Page) => page.waitForFunction(() => 'ready' in globalThis);
const view = (page: Page) => page.evaluate(async () => (await cloud.items('notes')).map((i) => [i.id, i.data]).sort());

for (const [name, type] of [['Chromium', chromium], ['WebKit', webkit]] as [string, BrowserType][]) {
  // CI では Chromium だけを入れている。WebKit は、入っている機械でだけ動かす
  const skip = name === 'WebKit' && !existsSync(type.executablePath()) ? 'WebKit が入っていない' : false;

  test(`${name}：オフラインで書く → 開き直す → つなぐ、が通る`, { skip, timeout: 60_000 }, async () => {
    const s = await site('127.0.0.1');
    const profile = mkdtempSync(join(tmpdir(), 'eiscloud-'));
    let ctx = await type.launchPersistentContext(profile);
    try {
      let page = await ctx.newPage();
      await page.goto(s.url);
      await ready(page);
      const g = await page.evaluate(async (code) => {
        await cloud.register(code, 'browser');
        const g = await cloud.write((w) => {
          const g = w.createGroup('notes', 'private');
          w.put(g, 'a', 'online');
          return g;
        });
        if ((await cloud.sync()) !== 'ok') throw new Error('sync');
        return g;
      }, s.newCode());

      // オフラインで書いて、ブラウザごと終わらせる
      await ctx.setOffline(true);
      const outcome = await page.evaluate(async (g) => {
        await cloud.write((w) => { w.put(g, 'a', 'offline'); w.put(g, 'b', 'offline too'); });
        return cloud.sync();
      }, g);
      assert.equal(outcome, 'offline');
      await ctx.close();
      assert.equal(s.db.get<{ n: number }>('SELECT count(*) AS n FROM items')!.n, 1);

      ctx = await type.launchPersistentContext(profile);
      page = await ctx.newPage();
      await page.goto(s.url);
      await ready(page);
      assert.deepEqual(await view(page), [['a', 'offline'], ['b', 'offline too']]);
      assert.equal(await page.evaluate(() => cloud.pendingCount()), 2);

      // 届いたが返事がない → もう一度送る
      s.setCut(true);
      assert.equal(await page.evaluate(() => cloud.sync()), 'offline');
      s.setCut(false);
      assert.equal(await page.evaluate(() => cloud.sync()), 'ok');
      assert.equal(await page.evaluate(() => cloud.pendingCount()), 0);
      assert.equal((await page.evaluate((g) => cloud.history(g, 'a'), g)).versions.length, 1);

      // 同じ端末の2つ目のタブと、別の端末
      const tab = await ctx.newPage();
      await tab.goto(s.url);
      await ready(tab);
      await Promise.all([page, tab].map((p, i) => p.evaluate(async ([g, i]) => {
        for (let k = 0; k < 10; k++) {
          await cloud.write((w) => w.put(g, `tab${i}-${k}`, k));
          void cloud.sync();
        }
        while ((await cloud.pendingCount()) > 0) await cloud.sync();
      }, [g, i] as const)));
      await page.evaluate(() => cloud.sync());
      const other = await type.launch();
      const far = await other.newPage();
      await far.goto(s.url);
      await ready(far);
      await far.evaluate(async (code) => {
        await cloud.register(code, 'other');
        await cloud.sync();
      }, s.newCode());
      assert.equal((await view(far)).length, 22);
      assert.deepEqual(await view(page), await view(far));
      assert.deepEqual(await view(tab), await view(far));
      await other.close();
      assert.equal(s.db.get<{ n: number }>('SELECT count(*) AS n FROM versions')!.n, 1);
    } finally {
      await ctx.close();
      await s.close();
      rmSync(profile, { recursive: true, force: true });
    }
  });
}

test('Chromium：大きなファイルを送る途中で閉じ、開き直すと、続きから送る', { timeout: 120_000 }, async () => {
  const s = await site('127.0.0.1');
  const profile = mkdtempSync(join(tmpdir(), 'eiscloud-'));
  const [size, count] = [10 * LIMITS.partBytes, 10];
  let ctx = await chromium.launchPersistentContext(profile);
  const other = await chromium.launch();
  try {
    let page = await ctx.newPage();
    await page.goto(s.url);
    await ready(page);
    const { g, id, hash } = await page.evaluate(async ([code, size]) => {
      await cloud.register(code, 'browser');
      const g = await cloud.write((w) => w.createGroup('notes', 'private'));
      const blob = makeBytes(size);
      const id = await cloud.addFile(g, blob);
      await cloud.write((w) => w.put(g, 'a', 'with file', [id]));
      cloud.start();
      return { g, id, hash: await digest(blob) };
    }, [s.newCode(), size] as const);
    while (s.parts.length < 3) await new Promise((done) => setTimeout(done, 5));
    await ctx.close();
    const before = [...s.parts];
    assert.ok(before.length < count, '途中で閉じられなかった');
    assert.equal(s.db.get<{ n: number }>('SELECT count(*) AS n FROM uses')!.n, 0);

    ctx = await chromium.launchPersistentContext(profile);
    page = await ctx.newPage();
    await page.goto(s.url);
    await ready(page);
    const [waiting] = await page.evaluate(() => cloud.files());
    assert.equal(waiting!.state, 'waiting');
    assert.ok(waiting!.done >= (before.length - 1) * LIMITS.partBytes && waiting!.done < size);
    // 閉じたタブがまだ送っているかもしれないので、少し待ってから引き継ぐ
    await page.evaluate(async () => {
      cloud.start();
      while ((await cloud.pendingCount()) > 0) await new Promise((done) => setTimeout(done, 100));
    });
    // 預かったと返した部分は、1回ずつしか送っていない
    assert.deepEqual([...s.parts].sort((a, b) => a - b), Array.from({ length: count }, (_, i) => i));

    const far = await other.newPage();
    await far.goto(s.url);
    await ready(far);
    const open = ([g, id]: readonly [string, string]) => cloud.openFile(g, id).then(digest);
    await far.evaluate(async (code) => {
      await cloud.register(code, 'other');
      await cloud.sync();
    }, s.newCode());
    assert.equal(await far.evaluate(open, [g, id] as const), hash);
    // 一度開いたものは、開き直したあとも、つながっていなくても開ける
    await far.reload();
    await ready(far);
    await far.context().setOffline(true);
    assert.equal(await far.evaluate(open, [g, id] as const), hash);
  } finally {
    await other.close();
    await ctx.close();
    await s.close();
    rmSync(profile, { recursive: true, force: true });
  }
});

test('Chromium：「送れなかった分」を入れ直す間に、別のタブの同期と重なっても、ファイルは失われない', { timeout: 120_000 }, async () => {
  const s = await site('127.0.0.1');
  const two = s.addPerson('two');
  const browser = await chromium.launch();
  try {
    const [mine, theirs] = [await browser.newContext(), await browser.newContext()];
    const enter = async (ctx: typeof mine, code?: string): Promise<Page> => {
      const page = await ctx.newPage();
      await page.goto(s.url);
      await ready(page);
      if (code) await page.evaluate((code) => cloud.register(code, 'browser'), code);
      return page;
    };
    const owner = await enter(mine, s.newCode());
    const page = await enter(theirs, s.newCode(two));
    const tab = await enter(theirs);
    const count = 12;
    const groups = await owner.evaluate(async (count) => {
      const groups = await cloud.write((w) => Array.from({ length: count }, () => w.createGroup('notes', 'family')));
      if ((await cloud.sync()) !== 'ok') throw new Error('sync');
      return groups;
    }, count);
    await page.evaluate(async (groups) => {
      await cloud.sync();
      for (const [i, g] of groups.entries()) {
        const id = await cloud.addFile(g, new Blob([`photo ${i}`]));
        await cloud.write((w) => w.put(g, 'a', i, [id]));
      }
    }, groups);
    await owner.evaluate(async (groups) => {
      await cloud.write((w) => groups.forEach((g) => w.share(g, 'private')));
      if ((await cloud.sync()) !== 'ok') throw new Error('sync');
    }, groups);
    await page.evaluate(async () => {
      for (let i = 0; i < 3; i++) {
        await cloud.sync();
        await cloud.sendFiles();
      }
    });
    assert.equal(await page.evaluate(async () => (await cloud.held()).length), count);
    // 入れ直しと、2つのタブの同期を、いろいろな間隔で重ねる
    const syncing = tab.evaluate(async () => {
      for (let i = 0; i < 40; i++) await cloud.sync();
    });
    await page.evaluate(async () => {
      for (const [i, h] of (await cloud.held()).entries()) {
        const syncs = cloud.sync();
        await new Promise((done) => setTimeout(done, i * 2));
        await cloud.saveHeldAsNew(h.k, (_, ids) => [...ids.values()]);
        await syncs;
      }
    });
    await syncing;
    const got = await page.evaluate(async () => {
      while ((await cloud.pendingCount()) > 0) {
        await cloud.sync();
        await cloud.sendFiles();
      }
      const items = await cloud.items('notes');
      const texts = await Promise.all(items.map(async (i) => (await cloud.openFile(i.group, i.files![0]!.id)).text()));
      return { texts: texts.sort(), held: (await cloud.held()).length };
    });
    assert.deepEqual(got, { texts: Array.from({ length: count }, (_, i) => `photo ${i}`).sort(), held: 0 });
    assert.equal(s.db.get<{ n: number }>('SELECT count(*) AS n FROM uses WHERE file IS NOT NULL')!.n, count);
  } finally {
    await browser.close();
    await s.close();
  }
});

test('http の LAN のページ（保護されていないページ）でも、オンラインだけの動きが使える', { timeout: 60_000 }, async () => {
  const s = await site('lan.test');
  const browser = await chromium.launch({ args: ['--host-resolver-rules=MAP lan.test 127.0.0.1'] });
  try {
    const page = await browser.newPage();
    await page.goto(s.url);
    await ready(page);
    assert.equal(await page.evaluate(() => isSecureContext), false);
    const g = await page.evaluate(async (code) => {
      await openCloud({ mode: 'online' });
      await cloud.register(code, 'lan');
      return cloud.write((w) => {
        const g = w.createGroup('notes', 'private');
        w.put(g, 'a', 'saved');
        return g;
      });
    }, s.newCode());
    assert.equal(s.db.get<{ n: number }>('SELECT count(*) AS n FROM items')!.n, 1);
    // ファイルも送って、受け取れる。crypto.subtle がないので、自前の SHA-256 で確認する
    const [sent, got] = await page.evaluate(async ([g, size]) => {
      const blob = makeBytes(size);
      const id = await cloud.addFile(g, blob);
      await cloud.write((w) => w.put(g, 'a', 'saved', [id]));
      await openCloud({ mode: 'online' });
      await cloud.sync();
      return [await digest(blob), await digest(await cloud.openFile(g, id))];
    }, [g, LIMITS.partBytes + 1024] as const);
    assert.equal(got, sent);
    await page.context().setOffline(true);
    const code = await page.evaluate((g) => cloud.write((w) => w.put(g, 'a', 'lost')).then(() => 'saved', (e) => (e as { code: string }).code), g);
    assert.equal(code, 'offline');
    await page.context().setOffline(false);
    await page.reload(); // 鍵だけが残っていて、登録し直さなくてよい
    await ready(page);
    await page.evaluate(async () => {
      await openCloud({ mode: 'online' });
      await cloud.sync();
    });
    assert.deepEqual(await view(page), [['a', 'saved']]);
  } finally {
    await browser.close();
    await s.close();
  }
});

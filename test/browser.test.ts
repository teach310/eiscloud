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
import { cli, kill, serve, side } from './process.ts';

const SRC = join(import.meta.dirname, '../src');
declare global {
  var cloud: Cloud;
  var openCloud: (o?: CloudOptions) => Promise<void>;
}
const PAGE = `<!doctype html><script type="module">
import { Cloud } from '/src/client/index.ts';
globalThis.openCloud = async (o) => { globalThis.cloud = await Cloud.open(o); };
await openCloud();
globalThis.ready = true;
</script>`;

/** 試験用のページと、クラウドの窓口を、同じ場所から出す */
async function site(host: string) {
  const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
  const file = join(dir, 'x.db');
  const person = cli(file, 'person', 'add', 'one', '--admin');
  const { child, port } = await serve(file);
  let cut = false; // 受け取ったあと、返事を返さずに切る
  const server = createServer((req, res) => {
    const path = req.url ?? '/';
    if (path.startsWith('/v1/')) {
      const { method, headers } = req;
      const to = request({ host: '127.0.0.1', port, path, method, headers }, (reply) => {
        if (cut) return void req.socket.destroy();
        res.writeHead(reply.statusCode!, reply.headers);
        reply.pipe(res);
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
    db: side(file), newCode: () => cli(file, 'code', person), url: `http://${host}:${(server.address() as AddressInfo).port}/`,
    setCut: (v: boolean) => (cut = v),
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

import assert from 'node:assert/strict';
import { type TestContext, test } from 'node:test';
import { httpTransport } from '../src/client/transport.ts';

/** 時計を手で進める。pieces は、返事の中身と、その前に待つ秒数。はじめの待ちは、返事が始まるまで */
async function run(t: TestContext, body: unknown, pieces: [number, string][]) {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  // AbortSignal.timeout は、手で進める時計を見ないので、同じ動きのものに替える
  t.mock.method(AbortSignal, 'timeout', (ms: number) => {
    const own = new AbortController();
    setTimeout(() => own.abort(), ms);
    return own.signal;
  });
  const after = (s: number, signal: AbortSignal) => new Promise<void>((go, fail) => {
    setTimeout(go, s * 1000);
    signal.addEventListener('abort', () => fail(new Error('aborted')));
  });
  t.mock.method(globalThis, 'fetch', async (_: string, { signal }: { signal: AbortSignal }) => {
    const [first, ...rest] = pieces;
    await after(first![0], signal);
    return new Response(new ReadableStream({
      async start(c) {
        try {
          c.enqueue(new TextEncoder().encode(first![1]));
          for (const [s, text] of rest) {
            await after(s, signal);
            c.enqueue(new TextEncoder().encode(text));
          }
          c.close();
        } catch (e) {
          c.error(e);
        }
      },
    }));
  });
  let now = 0;
  let ended: { at: number; body?: unknown } | null = null;
  httpTransport('')('/v1/sync', null, body).then((r) => (ended = { at: now, body: r.body }), () => (ended = { at: now }));
  for (; !ended && now < 1000; now++) {
    for (let i = 0; i < 20; i++) await Promise.resolve();
    await new Promise((done) => setImmediate(done));
    if (!ended) t.mock.timers.tick(1000);
  }
  return ended as { at: number; body?: unknown } | null;
}

test('返事が少しずつでも届いていれば、全体で30秒を超えても切らない', async (t) => {
  assert.deepEqual((await run(t, {}, [[20, '{"a":'], [20, '"b'], [20, '"}']]))?.body, { a: 'b' });
});
test('返事が途中で止まったら、60秒で切る', async (t) => {
  const { at, body } = (await run(t, {}, [[20, '{"a":'], [500, '1}']]))!;
  assert.equal(body, undefined);
  assert.ok(at >= 80 && at <= 82, `${at} 秒`);
});
test('返事が始まるまでは、送る量に合わせて長く待つ', async (t) => {
  assert.deepEqual((await run(t, 'x'.repeat(768 * 1024), [[150, '{}']]))?.body, {});
});
test('小さなものを送って返事がなければ、60秒で切る', async (t) => {
  const { at, body } = (await run(t, {}, [[500, '{}']]))!;
  assert.equal(body, undefined);
  assert.ok(at >= 60 && at <= 62, `${at} 秒`);
});

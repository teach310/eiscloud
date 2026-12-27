import assert from 'node:assert/strict';
import { test } from 'node:test';
import { LIMITS, type OpResult } from '../src/shared/protocol.ts';
import { World, random } from './harness.ts';
import { BAD_NUMBERS, BAD_STRINGS, KEYS, NUMBERS, STRINGS, answer, damage, oddJson, tiedNumber } from './odd-json.ts';

// 端末は JavaScript で中身を読み書きするので、サーバーの JSON の読み方と書き方も、JavaScript と同じにする。
// 答えは、この場の JSON.parse と JSON.stringify で作る

function setup() {
  const w = new World();
  const person = w.person('one', true);
  const code = w.app.accounts.issueCode(person)!.code;
  const { key } = w.call('/v1/register', null, { code, name: 'd' }).body as { key: string };
  const post = (path: string, raw: Buffer | string) => w.app.call(path, `Bearer ${key}`, Buffer.from(raw as string));
  const group = `${person}.${'a'.repeat(32)}`;
  let n = 0;
  /** 中身を、書いた文字のまま送る。返すのは、結果の並び */
  const put = (texts: string[]): string[] => {
    const ops = texts.map((t) => `{"uid":"u${n}","kind":"put","group":"${group}","at":0,"scope":"private","base":0,"baseVer":null,"id":"i${n++}","data":${t}}`);
    const { status, text } = post('/v1/sync', `{"token":null,"now":0,"ops":[${ops.join()}]}`);
    assert.equal(status, 200);
    return (JSON.parse(text) as { results: OpResult[] }).results.map((r) => r.status);
  };
  post('/v1/sync', `{"token":null,"now":0,"ops":[{"uid":"g","kind":"group","group":"${group}","service":"notes","at":0}]}`);
  const stored = (): string[] => w.app.db.all<{ data: string }>('SELECT data FROM items ORDER BY seq').map((i) => i.data);
  return { w, post, put, stored };
}

test('中身は、JavaScript が書き直したのと同じ文字で残り、同じ文字で返る', () => {
  const { w, post, put, stored } = setup();
  const r = random(Math.floor(Math.random() * 1e9));
  const pairs = KEYS.flatMap((a) => KEYS.map((b) => `{"z":0,${a}:1, ${b} : 2,"3":3}`));
  const many = `{${Array.from({ length: 40 }, (_, i) => `"${(i * 7) % 30}${i % 2 ? 'x' : ''}":${i}`).join()}}`;
  assert.equal(answer('729456352558012.25'), '729456352558012.2');
  const tied = Array.from({ length: 20 }, () => `[${Array.from({ length: 500 }, () => tiedNumber(r)).join()}]`);
  const texts = [...tied, ...NUMBERS, ...STRINGS, ...pairs, many, ...Array.from({ length: 1500 }, () => oddJson(r))];
  for (let i = 0; i < texts.length; i += 50) assert.ok(put(texts.slice(i, i + 50)).every((s) => s === 'ok'));
  const got = stored();
  texts.forEach((t, i) => assert.equal(got[i], answer(t), t));

  // 返事は、入れたものを JSON.stringify した形と、1文字も違わない
  let token: string | null = null;
  for (let more = true; more;) {
    const { text } = post('/v1/sync', JSON.stringify({ token, now: 0, ops: [] }));
    const reply = JSON.parse(text) as { token: string; more: boolean };
    assert.equal(text, JSON.stringify(reply));
    ({ token, more } = reply);
  }
  w.end();
});

test('正しい JSON かどうかの見分けが、JavaScript と同じ', () => {
  const { w, post } = setup();
  const r = random(Math.floor(Math.random() * 1e9));
  const bodies: Buffer[] = [...BAD_NUMBERS, ...BAD_STRINGS, ...NUMBERS, ...STRINGS].map((t) => Buffer.from(`{"a":${t}}`));
  for (let i = 0; i < 4000; i++) {
    const raw = Buffer.from(`{"a":${oddJson(r, 3, i % 2 === 0)}}`);
    bodies.push(i % 3 === 0 ? damage(r, raw) : raw);
  }
  const seen = new Set<number>();
  for (const body of bodies) {
    let want = 400;
    try {
      const v: unknown = JSON.parse(body.toString('utf8'));
      if (typeof v === 'object' && v !== null && !Array.isArray(v)) want = 200;
    } catch { /* 400 */ }
    seen.add(want);
    assert.equal(post('/v1/me', body).status, want, body.toString('latin1'));
  }
  assert.equal(seen.size, 2);
  w.end();
});

test('入れ子の深さと大きさの上限は、書き直したあとの形で数える', () => {
  const { w, put } = setup();
  const nest = (n: number, a: string, b: string) => a.repeat(n) + b.repeat(n);
  const deep = LIMITS.dataDepth;
  for (const [a, b] of [['[', ']'], ['{"a":[', ']}'], [' [ 1 , ', ' ] ']] as const) {
    const step = a.includes('{') ? 2 : 1;
    const inner = a.includes('1') ? '0' : '';
    const at = (n: number) => a.repeat(n / step) + inner + b.repeat(n / step);
    assert.deepEqual(put([at(deep), at(deep + step), at(deep * 50)]), ['ok', 'invalid', 'invalid']);
  }
  // 同じキーで上書きされて消える所は、数えない
  assert.deepEqual(put([`{"a":${nest(deep + 5, '[', ']')},"a":1}`]), ['ok']);
  for (const c of ['a', 'é', '日', '😀', '\\u00e9', '\\ud83d\\ude00', '\\ud800', '\\/', '\\n', '\\u0001', '\\u000a']) {
    const size = Buffer.byteLength(JSON.stringify(JSON.parse(`"${c}"`))) - 2;
    const fits = Math.floor((LIMITS.dataBytes - 2) / size);
    const pad = 'b'.repeat(LIMITS.dataBytes - 2 - fits * size);
    assert.deepEqual(put([`"${c.repeat(fits)}${pad}"`]), ['ok'], c);
    assert.deepEqual(put([`"${c.repeat(fits)}${pad}b"`]), ['invalid'], c);
  }
  w.end();
});

// 本物のプロセスを2つ（TypeScript と Rust）動かし、同じバイト列をそのまま送って、返事とログを比べる
import { execFileSync, spawn } from 'node:child_process';
import { copyFileSync, mkdtempSync, rmSync } from 'node:fs';
import { connect } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { BIN } from './testkit.ts';

const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
const OLD = [process.execPath, join(import.meta.dirname, '../src/server/cli.ts')];
const [first, second] = [join(dir, 'a.db'), join(dir, 'b.db')];
const cli = (cmd: string[], db: string, ...args: string[]): string =>
  execFileSync(cmd[0]!, [...cmd.slice(1), ...args], { env: { ...process.env, EISCLOUD_DB: db }, encoding: 'utf8' }).trim();

async function serve(cmd: string[], db: string) {
  const child = spawn(cmd[0]!, [...cmd.slice(1), 'serve'], { env: { ...process.env, EISCLOUD_DB: db, EISCLOUD_PORT: '0' }, stdio: ['ignore', 'pipe', 'inherit'] });
  let out = '';
  const port = await new Promise<number>((done) => child.stdout.on('data', (d) => {
    out += d;
    const m = /"port":(\d+)/.exec(out);
    if (m) done(Number(m[1]));
  }));
  const logs = (): string[] => out.trim().split('\n').slice(1).map((l) => { const e = JSON.parse(l); return `${e.event} ${e.route ?? e.kind} ${e.status ?? ''}`; });
  return { child, port, logs };
}
type Part = Buffer | number; // 数は、待つミリ秒
async function send(port: number, parts: Part[], end: boolean): Promise<string> {
  const chunks: Buffer[] = [];
  let closed = false;
  const c = connect(port, '127.0.0.1');
  c.on('data', (d) => chunks.push(d)).on('error', () => undefined).on('close', () => (closed = true));
  await new Promise((done) => c.once('connect', done));
  for (const p of parts) {
    if (typeof p === 'number') await new Promise((done) => setTimeout(done, p));
    else c.write(p);
  }
  if (end) c.end();
  let size = -1;
  for (let i = 0; i < 60; i++) { // 200ミリ秒、何も増えなければ終わり
    await new Promise((done) => setTimeout(done, 200));
    const now = chunks.reduce((n, b) => n + b.length, 0);
    if (closed || (now === size && now > 0)) break;
    size = now;
  }
  const open = !closed;
  c.destroy();
  const text = Buffer.concat(chunks).toString('latin1');
  // 日付と、接続を使い続ける長さの知らせと、見出しの順番と大文字小文字は、比べない
  const shown = text.replace(/HTTP\/1\.\d \d+ [^\r]*\r\n([^]*?)\r\n\r\n/g, (all, h: string) => {
    const lines = h.split('\r\n').map((l) => l.replace(/^[^:]+/, (n) => n.toLowerCase())).filter((l) => !/^(date|keep-alive|connection: keep-alive)/i.test(l)).sort();
    return `${all.slice(9, 12)} ${lines.join(' | ')}\n`;
  });
  return `${shown}${open ? ' [つながったまま]' : ' [閉じた]'}`;
}

cli(OLD, first, 'person', 'add', 'Taro', '--admin', '--id', 'person-1');
cli(OLD, first, 'person', 'add', '😀 x', '--id', 'person-2');
cli(OLD, first, 'code', 'person-1');
const old1 = await serve(OLD, first);
const reg = (port: number) => (code: string) => fetch(`http://127.0.0.1:${port}/v1/register`, { method: 'POST', body: JSON.stringify({ code, name: 'd' }) }).then((r) => r.json() as Promise<{ key: string }>);
const { key } = await reg(old1.port)(cli(OLD, first, 'code', 'person-1'));
await new Promise((done) => { old1.child.once('exit', done); old1.child.kill('SIGTERM'); });
copyFileSync(first, second); // TypeScript 版が作ったデータベースを、Rust 版でそのまま開く
const [a, b] = [await serve(OLD, first), await serve([BIN], second)];

const A = `Authorization: Bearer ${key}\r\n`;
const H = 'Host: x\r\n';
const sync = '{"token":null,"now":0,"ops":[]}';
const req = (line: string, headers: string, body: string | Buffer = ''): Buffer =>
  Buffer.concat([Buffer.from(`${line} HTTP/1.1\r\n${H}${headers}Content-Length: ${Buffer.byteLength(body)}\r\n\r\n`, 'latin1'), Buffer.from(body)]);
const chunk = (s: string | Buffer): Buffer => Buffer.concat([Buffer.from(`${Buffer.byteLength(s).toString(16)}\r\n`), Buffer.from(s), Buffer.from('\r\n')]);
const chunked = (line: string, headers: string, ...bodies: (string | Buffer)[]): Buffer =>
  Buffer.concat([Buffer.from(`${line} HTTP/1.1\r\n${H}${headers}Transfer-Encoding: chunked\r\n\r\n`), ...bodies.map(chunk), Buffer.from('0\r\n\r\n')]);
const MB2 = 2 * 1024 * 1024;
const me = 'POST /v1/me';
const cases: Record<string, [Part[], boolean?]> = {
  '鍵なし': [[req('POST /v1/sync', '', sync)]],
  '鍵なし GET': [[req('GET /', '')]],
  '鍵なし 登録の GET': [[req('GET /v1/register', '')]],
  '鍵なし 大きい本文': [[req('POST /v1/sync', '', 'x'.repeat(MB2 + 10))]],
  '鍵なし 長さだけ大きい': [[Buffer.from(`POST /v1/sync HTTP/1.1\r\n${H}Content-Length: 99999999\r\n\r\n{`)]],
  '名乗り': [[req('POST /v1/me', 'Tailscale-User-Login: person-1\r\nX-Forwarded-User: person-1\r\n', '{}')]],
  'me': [[req(me, A, '{}')]],
  'me 小文字の見出し': [[req(me, `authorization: Bearer ${key}\r\n`, '{}')]],
  'me 小文字の bearer': [[req(me, `Authorization: bearer ${key}\r\n`, '{}')]],
  'me 前後の空白': [[req(me, `Authorization:   Bearer ${key}  \r\n`, '{}')]],
  'me 見出しが2つ（正しいのが先）': [[req(me, `${A}Authorization: Bearer x\r\n`, '{}')]],
  'me 見出しが2つ（正しいのがあと）': [[req(me, `Authorization: Bearer x\r\n${A}`, '{}')]],
  'me 見出しに日本語': [[req(me, `Authorization: Bearer é${key}\r\n`, '{}')]],
  'GET': [[req('GET /v1/me', A)]], 'HEAD': [[req('HEAD /v1/me', A)]], 'PUT': [[req('PUT /v1/me', A, '{}')]], 'OPTIONS': [[req('OPTIONS *', A)]],
  '?付き': [[req('POST /v1/me?x=1', A, '{}')]], '?だけ': [[req('POST /v1/me?', A, '{}')]], '最後に/': [[req('POST /v1/me/', A, '{}')]],
  '//': [[req('POST //v1/me', A, '{}')]], '%': [[req('POST /v1/%6de', A, '{}')]], '大文字の道': [[req('POST /V1/ME', A, '{}')]], '..': [[req('POST /v1/x/../me', A, '{}')]],
  'http://の形': [[req('POST http://x/v1/me', A, '{}')]], '知らない道と壊れた本文': [[req('POST /v1/none', A, '{')]],
  '本文なし': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}${A}\r\n`)]], '本文が空': [[req(me, A, '')]],
  'BOM': [[req(me, A, '\ufeff{}')]], '正しくない UTF-8': [[req('POST /v1/people/add', A, Buffer.from('7b226e616d65223a22ff80c341e282f09f9822 7d'.replace(' ', ''), 'hex'))]],
  '前後の空白': [[req(me, A, ' \r\n\t{} \n')]], 'content-encoding は見ない': [[req(me, `${A}Content-Encoding: gzip\r\nContent-Type: text/plain\r\n`, '{}')]],
  '分けて送る': [[chunked(me, A, '{', '"a"', ':1}')]], '分けて送る（遅い）': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}${A}Content-Length: 2\r\n\r\n{`), 150, Buffer.from('}')]],
  '上限ちょうど': [[req(me, A, `{"a":"${'x'.repeat(MB2 - 8)}"}`)]], '上限+1': [[req(me, A, `{"a":"${'x'.repeat(MB2 - 7)}"}`)]],
  '上限ちょうど（日本語はバイトで数える）': [[req(me, A, `{"a":"${'日'.repeat(699048)}"}`)]], '上限+1（日本語）': [[req(me, A, `{"a":"${'日'.repeat(699048)}a"}`)]],
  '分けて送って上限+1': [[chunked(me, A, `{"a":"${'x'.repeat(MB2 - 7)}"}`)]], '分けて送って上限ちょうど': [[chunked(me, A, `{"a":"${'x'.repeat(MB2 - 8)}"}`)]],
  '長さだけ上限を超える': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}${A}Content-Length: 2097153\r\n\r\n{`)]],
  '登録 4096': [[req('POST /v1/register', '', `{"code":"x","name":"d","a":"${'x'.repeat(4096 - 30)}"}`)]], '登録 4097': [[req('POST /v1/register', '', `{"code":"x","name":"d","a":"${'x'.repeat(4096 - 29)}"}`)]],
  '登録 壊れた本文': [[req('POST /v1/register', '', '{')]], '登録に鍵を付ける': [[req('POST /v1/register', A, '{}')]], '登録 ?付き': [[req('POST /v1/register?', '', '{}')]],
  '続けて2つ': [[Buffer.concat([req(me, A, '{}'), req('POST /v1/devices/remove', A, '{"device":"nobody-1"}')])]],
  '413のあとに続ける': [[Buffer.concat([req(me, A, 'x'.repeat(MB2 + 1)), req(me, A, '{}')])]],
  '100-continue': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}${A}Expect: 100-continue\r\nContent-Length: 2\r\n\r\n`), 100, Buffer.from('{}')]],
  'Connection: close': [[req(me, `${A}Connection: close\r\n`, '{}')]],
  '送る側だけ閉じる': [[req(me, A, '{}')], true],
  '本文の途中で閉じる': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}${A}Content-Length: 20\r\n\r\n{`)], true],
  'HTTP/1.0': [[Buffer.from(`POST /v1/me HTTP/1.0\r\n${A}Content-Length: 2\r\n\r\n{}`)]],
  'Host なし': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${A}Content-Length: 2\r\n\r\n{}`)]],
  'HTTP でない': [[Buffer.from('garbage\r\n\r\n')]], '長さが数でない': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}${A}Content-Length: x\r\n\r\n{}`)]],
  '長さと分割の両方': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}${A}Content-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n`)]],
  '長さが2つ': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}${A}Content-Length: 2\r\nContent-Length: 3\r\n\r\n{}`)]],
  '見出しが大きい': [[req(me, `${A}X: ${'x'.repeat(20_000)}\r\n`, '{}')]],
  '見出しが少し大きい': [[req(me, `${A}X: ${'x'.repeat(14_000)}\r\n`, '{}')]],
  '分割の長さが壊れている': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}${A}Transfer-Encoding: chunked\r\n\r\nzz\r\n{}\r\n0\r\n\r\n`)]],
  '見出しのあとに空白': [[Buffer.from(`POST /v1/me HTTP/1.1\r\n${H}Authorization : Bearer ${key}\r\nContent-Length: 2\r\n\r\n{}`)]],
};
let same = 0;
for (const [name, [parts, end]] of Object.entries(cases)) {
  const [la, lb] = [a.logs().length, b.logs().length];
  const [x, y] = await Promise.all([send(a.port, parts, !!end), send(b.port, parts, !!end)]);
  const id = (t: string): string => t.replace(/"id":"[0-9a-f]{24}"/g, '"id":"…"');
  const [p, q] = [a.logs().slice(la).join(), b.logs().slice(lb).join()];
  if (id(x) === id(y) && p === q) same++;
  else console.log(`違う: ${name}\n  TS   ${id(x).slice(0, 400)} ログ: ${p}\n  Rust ${id(y).slice(0, 400)} ログ: ${q}`);
}
console.log(`${Object.keys(cases).length} 通りのうち ${same} が同じ`);
for (const s of [a, b]) await new Promise((done) => { s.child.once('exit', (code) => { console.log('終了', code); done(0); }); s.child.kill('SIGTERM'); });
rmSync(dir, { recursive: true });

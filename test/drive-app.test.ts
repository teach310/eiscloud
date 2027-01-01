import assert from 'node:assert/strict';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer as createHttpServer } from 'node:http';
import { type AddressInfo, createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { type TestContext, test } from 'node:test';
import { Program } from './device.ts';
import { cli, kill, serve, side } from './process.ts';
import { TESTKIT } from './testkit.ts';

// eisdrive の回すアプリ（drive-app/）を、本物のサーバーにつなぐ

const APP = join(TESTKIT, '../eisdrive-app-device');
const MB = 1024 * 1024;
const MINE = '自分だけ';
const FAMILY = '家族';

const sleep = (ms: number): Promise<void> => new Promise((done) => setTimeout(done, ms));

async function until(what: () => string, ok: () => boolean | Promise<boolean>, each?: () => Promise<unknown>): Promise<void> {
  const end = Date.now() + 30_000;
  for (let i = 0; !(await ok()); i++) {
    assert.ok(Date.now() < end, what());
    // 消すのを送る前に待つ時間などは、時計を進めて越える
    if (each && i % 60 === 59) await each();
    await sleep(50);
  }
}

interface State {
  status: string;
  looks: number;
  questions: string;
}

class Pc {
  readonly base: string;
  readonly #start: () => Promise<Program>;
  program!: Program;
  last: State = { status: 'None', looks: 0, questions: '-' };
  constructor(base: string, start: () => Promise<Program>) {
    this.base = base;
    this.#start = start;
  }
  async open(): Promise<void> {
    this.program = await this.#start();
  }
  async ok(...words: (string | number)[]): Promise<void> {
    assert.equal(await this.program.ask(...words), 'ok', words[0]?.toString());
  }
  /** 使い始めて、回しはじめる */
  async begin(code: string, ...more: string[]): Promise<void> {
    await this.ok('setup', code, ...more);
    await this.ok('run');
  }
  async state(): Promise<State> {
    const [status, looks, , ...questions] = (await this.program.ask('state')).split(' ');
    this.last = { status: status!, looks: Number(looks), questions: questions.join(' ') };
    return this.last;
  }
  /** 前に聞いてから見せた様子 */
  history(): Promise<string> {
    return this.program.ask('history');
  }
  async shows(status: string): Promise<void> {
    await until(
      () => `${status} にならない：${this.last.status}`,
      async () => (await this.state()).status === status,
    );
  }
  path(name: string, area = MINE): string {
    return join(this.base, 'folders', area, name);
  }
  /** フォルダの中身。名前と、中身のハッシュ */
  files(area = MINE): Record<string, string> {
    const dir = this.path('', area);
    const out: Record<string, string> = {};
    if (!existsSync(dir)) return out;
    for (const name of readdirSync(dir).sort()) {
      if (name === '.eisdrive') continue;
      try {
        out[name] = createHash('sha256').update(readFileSync(join(dir, name))).digest('hex');
      } catch (e) {
        // 一覧を取ったあとに、移されたもの
        if ((e as NodeJS.ErrnoException).code !== 'ENOENT') throw e;
      }
    }
    return out;
  }
  /** 強制終了するまで待って、開き直す */
  async died(): Promise<void> {
    if (this.program.child.signalCode === null) await once(this.program.child, 'exit');
    assert.equal(this.program.child.signalCode, 'SIGABRT');
    await this.open();
  }
}

/** pcs のフォルダが同じになって、どれも「同期済み」になる */
async function synced(pcs: Pc[], area = MINE): Promise<void> {
  await until(
    () => `そろわない：${pcs.map((p) => `${p.last.status} ${Object.keys(p.files(area)).join(',')}`).join(' / ')}`,
    async () => {
      const states = [];
      for (const pc of pcs) states.push((await pc.state()).status);
      const files = pcs.map((pc) => JSON.stringify(pc.files(area)));
      return states.every((s) => s === 'Synced') && files.every((f) => f === files[0]);
    },
    async () => {
      for (const pc of pcs) await pc.ok('later', 40_000);
    },
  );
}

async function site(t: TestContext, more: Record<string, string> = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'eisdrive-app-'));
  const db = join(dir, 'x.db');
  const person = cli(db, 'person', 'add', 'one', '--admin');
  const env = { EISCLOUD_FREE_GB: '0', ...more };
  let { child, port } = await serve(db, 0, env);
  const programs: Program[] = [];
  t.after(async () => {
    for (const p of programs) await p.kill();
    // 止めたままの試験がある。終わったものを kill すると、終わりを待ち続ける
    if (child.exitCode === null && child.signalCode === null) await kill(child, 'SIGKILL');
    rmSync(dir, { recursive: true, force: true });
  });
  return {
    db,
    person,
    get url(): string {
      return `http://127.0.0.1:${port}`;
    },
    /** 別の端末が、ID を決めて「自分だけ」のまとまりを作る */
    async makeGroup(group: string): Promise<void> {
      const post = async (path: string, body: object, key?: string): Promise<{ key: string; status: string }> => {
        const headers = { 'content-type': 'application/json', ...(key ? { authorization: `Bearer ${key}` } : {}) };
        const res = await fetch(`http://127.0.0.1:${port}${path}`, { method: 'POST', headers, body: JSON.stringify(body) });
        assert.equal(res.status, 200, path);
        return (await res.json()) as { key: string; status: string };
      };
      const { key } = await post('/v1/register', { code: cli(db, 'code', person), name: 'other' });
      const op = { kind: 'group', uid: randomUUID(), group, at: Date.now(), service: 'drive' };
      await post('/v1/sync', { token: null, tab: null, now: Date.now(), ops: [op] }, key);
    },
    code: (): string => cli(db, 'code', person),
    /** via は、サーバーの代わりにつなぐ先（中継） */
    async pc(name: string, via?: string): Promise<Pc> {
      const base = join(dir, name);
      mkdirSync(base);
      const pc = new Pc(base, async () => {
        const p = await Program.start(base, via ?? `http://127.0.0.1:${port}`, [], [], APP);
        programs.push(p);
        return p;
      });
      await pc.open();
      return pc;
    },
    groups: (): string[] =>
      side(db)
        .all<{ scope: string }>("SELECT scope FROM groups WHERE service = 'drive' ORDER BY scope")
        .map((g) => g.scope),
    stop: (): Promise<void> => kill(child, 'SIGKILL'),
    start: async (change: Record<string, string> = {}): Promise<void> => void ({ child } = await serve(db, port, { ...env, ...change })),
  };
}

test('2台で置いたものが届く。何もなければ見直さない。サーバーが止まっている間の変更も届く', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await two.begin(s.code());
  writeFileSync(one.path('a.txt'), 'a');
  await synced([one, two]);
  assert.deepEqual(Object.keys(two.files()), ['a.txt']);

  // 通信の部品は 0.1 秒ごとにサーバーを見るが、変わりがなければ見直さない
  await sleep(2000);
  const before = [(await one.state()).looks, (await two.state()).looks];
  await one.history();
  await sleep(3000);
  const after = [(await one.state()).looks, (await two.state()).looks];
  t.diagnostic(`見直した回数 ${before.join(',')} → 3秒後 ${after.join(',')}`);
  assert.deepEqual(after, before);
  assert.equal(await one.history(), '', '様子も変わらない');

  await s.stop();
  await one.shows('Stopped(Offline)');
  writeFileSync(one.path('a.txt'), 'edited while down');
  writeFileSync(one.path('b.txt'), 'b');
  await sleep(1000);
  assert.notEqual((await one.state()).status, 'Synced');
  await s.start();
  await synced([one, two]);
  assert.deepEqual(Object.keys(two.files()), ['a.txt', 'b.txt']);
  await one.ok('quit');
  await two.ok('quit');
});

test('することがなければ、あとの確認を待たずに「同期済み」。消すのを保留している間は「同期中」', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.ok('setup', s.code());
  await one.ok('run', 'patient');
  await two.begin(s.code());
  // synced() は時計を進めて合図を出すので、ここでは使わない。起動したあと
  await one.shows('Synced');
  // 変化のあと
  writeFileSync(one.path('a'), 'a');
  // 空のフォルダは止まるので、消さないものも置く
  writeFileSync(one.path('b'), 'b');
  await until(
    () => `届かない：${one.last.status}`,
    async () => Object.keys(two.files()).length === 2 && (await one.state()).status === 'Synced',
  );
  // 再開したあと
  await one.ok('pause');
  await one.shows('Paused');
  await one.ok('resume');
  await one.shows('Synced');

  await one.history();
  rmSync(one.path('a'));
  await one.shows('Checking');
  // 書いている途中のファイルを待つ時間（0.3 秒）を越えても、送る前は下がったまま
  await sleep(3000);
  assert.equal((await one.state()).status, 'Checking');
  assert.ok(!(await one.history()).split(';').includes('Synced'));
  assert.deepEqual(Object.keys(two.files()), ['a', 'b'], 'まだ送っていない');

  await one.ok('later', 40_000);
  await until(
    () => `消えない：${one.last.status}`,
    async () => !('a' in two.files()) && (await one.state()).status === 'Synced',
  );
});

test('たくさん消すと聞く。「戻す」で戻り、「消してよい」で、もう1台ではゴミ箱に移る', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await two.begin(s.code());
  const names = Array.from({ length: 20 }, (_, i) => `f${String(i).padStart(2, '0')}`);
  for (const name of names) writeFileSync(one.path(name), name);
  await synced([one, two]);

  const answered = async (answer: string): Promise<void> => {
    for (const name of names.slice(0, 14)) rmSync(one.path(name));
    await until(
      () => `聞かれない：${one.last.status}`,
      async () => (await one.state()).questions !== '-',
    );
    await one.ok('later', 120_000);
    await sleep(1500);
    assert.equal(Object.keys(two.files()).length, 20, '答える前は消えない');
    // 質問がある間、メニューは「同期済み」の代わりに「答えを待っています」を出す（drive-menu の view）
    assert.notEqual((await one.state()).questions, '-');
    // 答える前にさらに消した分は、様子の材料に出ない。質問が残るので、メニューは「同期済み」にならない
    rmSync(one.path(names[14]!));
    await sleep(1500);
    assert.notEqual((await one.state()).questions, '-');
    assert.equal(Object.keys(two.files()).length, 20, 'さらに消した分も、答える前は消えない');
    // 聞かれた分ではないので、戻しておく
    writeFileSync(one.path(names[14]!), names[14]!);
    await sleep(500);
    await one.ok('answer', one.last.questions.split(':')[0]!, answer);
  };
  await answered('restore');
  await synced([one, two]);
  assert.deepEqual(Object.keys(one.files()), names);
  assert.deepEqual(Object.keys(two.files()), names);

  await answered('allow');
  await until(
    () => `消えない：${Object.keys(two.files()).length}`,
    () => Object.keys(two.files()).length === 6,
    () => two.ok('later', 120_000),
  );
  await synced([one, two]);
  assert.equal(readdirSync(join(two.base, 'bin')).length, 14);
});

test('ほかの端末の削除を移すのを保留している間は、「同期済み」にしない', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await two.begin(s.code());
  const names = Array.from({ length: 16 }, (_, i) => `f${String(i).padStart(2, '0')}`);
  for (const name of names) writeFileSync(one.path(name), name);
  await synced([one, two]);
  await two.ok('quit');

  // 聞かれない数ずつ、間を空けて消す。止まっていた端末には、まとめて届く
  for (const batch of [names.slice(0, 8), names.slice(8, 15)]) {
    await one.ok('later', 3_700_000);
    for (const name of batch) rmSync(one.path(name));
    // 消すのを送る前の待ち（30秒）を越えて、送り終える
    for (let i = 0; i < 3; i++) {
      await sleep(1000);
      await one.ok('later', 40_000);
    }
    await synced([one]);
    assert.equal((await one.state()).questions, '-');
  }

  await two.ok('run');
  await sleep(3000);
  assert.equal((await two.state()).status, 'Checking');
  assert.equal(two.last.questions, '-');
  assert.ok(!(await two.history()).split(';').includes('Synced'));
  assert.deepEqual(Object.keys(two.files()), names, 'まだ移していない');

  // 保留の時間が過ぎると聞く。移し終わったら「同期済み」
  await until(
    () => `聞かれない：${two.last.status}`,
    async () => (await two.state()).questions !== '-',
    () => two.ok('later', 120_000),
  );
  await two.ok('answer', two.last.questions.split(':')[0]!, 'allow');
  await synced([one, two]);
  assert.deepEqual(Object.keys(two.files()), ['f15']);
  assert.equal(readdirSync(join(two.base, 'bin')).length, 15);
});

test('途中で強制終了しても、続きができ、まとまりは増えない', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  // まとまりを作る書き込みを、サーバーが受け取った直後
  await one.ok('die', 'group');
  one.program.tell('setup', s.code(), 'family');
  await one.died();
  assert.deepEqual(s.groups(), ['private']);
  // 登録は済んでいるので、番号は使わない
  await one.begin('used', 'family');
  assert.deepEqual(s.groups(), ['family', 'private']);
  await two.begin(s.code());

  // 大きいファイルを送る途中
  const big = randomBytes(9 * MB + 5);
  await one.ok('die', 'send');
  writeFileSync(one.path('big.bin'), big);
  await one.died();
  await one.ok('run');
  await synced([one, two]);

  // ゴミ箱に移す途中
  await two.ok('die', 'trash');
  rmSync(one.path('big.bin'));
  writeFileSync(one.path('next.txt'), 'n');
  await until(
    () => '終わらない',
    () => two.program.child.signalCode !== null,
    () => one.ok('later', 120_000),
  );
  await two.died();
  await two.ok('run');
  await synced([one, two]);
  assert.deepEqual(Object.keys(two.files()), ['next.txt']);
  assert.deepEqual(s.groups(), ['family', 'private']);
});

test('「家族」は、頼まれたときだけ作り、見えていれば使う', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await synced([one]);
  assert.deepEqual(s.groups(), ['private']);
  assert.ok(!existsSync(one.path('', FAMILY)));
  await one.ok('quit');

  // 使い始めたあとでも、頼めば増える
  await one.begin('used', 'family');
  await two.begin(s.code());
  writeFileSync(one.path('shared', FAMILY), 's');
  writeFileSync(one.path('secret'), 'm');
  await synced([one, two], FAMILY);
  await synced([one, two]);
  assert.deepEqual(Object.keys(two.files(FAMILY)), ['shared']);
  assert.deepEqual(Object.keys(two.files()), ['secret']);
  assert.deepEqual(s.groups(), ['family', 'private']);
});

test('決まったまとまりは、もっと小さい ID のものができても替えない', async (t) => {
  const s = await site(t);
  const one = await s.pc('one');
  await one.begin(s.code());
  for (const name of ['a', 'b', 'c']) writeFileSync(one.path(name), name);
  await synced([one]);
  await one.ok('quit');
  const before = one.files();
  const mine = (): string => /^mine (.*)$/m.exec(readFileSync(join(one.base, 'data', 'config'), 'utf8'))![1]!;
  const used = mine();
  // 2台がほぼ同時に使い始めたときのように、自分のまとまりがもう1つある
  const smaller = `${s.person}.${'-'.repeat(32)}`;
  assert.ok(smaller < used);
  await s.makeGroup(smaller);
  assert.deepEqual(s.groups(), ['private', 'private']);

  await one.begin('used', 'family');
  // 消すのを送る前に待つ時間などを越えても、フォルダは変わらない
  for (let i = 0; i < 5; i++) {
    await one.ok('later', 120_000);
    await sleep(500);
  }
  await synced([one]);
  assert.deepEqual(one.files(), before);
  assert.equal(mine(), used);
  assert.deepEqual(s.groups(), ['family', 'private', 'private']);
});

/** 端末とサーバーの間の中継。同期を止めて持ち、順番を決めて1つずつ通す */
async function relay(t: TestContext, url: () => string) {
  const held: (() => Promise<void>)[] = [];
  /** 0 でなければ、その回目の同期は、サーバーに届けてから、返事を返さずに切る */
  const cut = { at: 0 };
  let syncs = 0;
  const server = createHttpServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const forward = async (drop: boolean): Promise<void> => {
        const headers: Record<string, string> = { 'content-type': req.headers['content-type'] ?? 'application/json' };
        if (req.headers.authorization) headers['authorization'] = req.headers.authorization;
        const reply = await fetch(`${url()}${req.url}`, { method: req.method!, headers, body: Buffer.concat(chunks) });
        const body = Buffer.from(await reply.arrayBuffer());
        if (drop) return void res.destroy();
        const mark = reply.headers.get('x-eiscloud');
        res.writeHead(reply.status, { 'content-type': reply.headers.get('content-type') ?? '', ...(mark ? { 'x-eiscloud': mark } : {}) });
        res.end(body);
      };
      if (req.url !== '/v1/sync') return void forward(false);
      const drop = ++syncs === cut.at;
      held.push(() => forward(drop));
    });
  });
  await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  return { held, cut, url: `http://127.0.0.1:${(server.address() as AddressInfo).port}` };
}
type Relay = Awaited<ReturnType<typeof relay>>;

/** 中継で同期を止めながら使い始める。done は、答えが来たら入る */
function setting(pc: Pc, via: Relay, ...words: string[]) {
  const run = { via, done: undefined as string | undefined };
  void pc.program.ask('setup', ...words).then((line) => (run.done = line));
  return run;
}
/** 止めてある次の同期を通し、返事が届くまで待つ。もう終わっていれば、何もしない */
async function step(run: ReturnType<typeof setting>): Promise<void> {
  await until(
    () => '同期も終わりも来ない',
    () => run.done !== undefined || run.via.held.length > 0,
  );
  await run.via.held.shift()?.();
}
async function finish(run: ReturnType<typeof setting>): Promise<string> {
  while (run.done === undefined) await step(run);
  return run.done;
}

/** a を n 個と b を n 個並べる、すべての順番 */
function orders(a: number, b: number): string[] {
  if (a === 0 || b === 0) return ['a'.repeat(a) + 'b'.repeat(b)];
  return [...orders(a - 1, b).map((o) => `a${o}`), ...orders(a, b - 1).map((o) => `b${o}`)];
}

/** 設定に書いた、まとまり */
function chosen(pc: Pc): string {
  const config = readFileSync(join(pc.base, 'data', 'config'), 'utf8');
  return config.split('\n').filter((line) => /^(mine|family) /.test(line)).join(' ');
}

test('あとから、もっと小さい ID のまとまりが届いても、始める端末は、先に届いたほうを選ぶ', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await s.makeGroup(`${s.person}.${'-'.repeat(32)}`);
  await two.begin(s.code());
  assert.equal(chosen(two), chosen(one));
  writeFileSync(one.path('a'), 'a');
  await synced([one, two]);
  assert.deepEqual(Object.keys(two.files()), ['a']);
});

for (const [title, more, turns] of [
  ['「自分だけ」', [], 3],
  ['「家族」も', ['family'], 4],
] as const) {
  test(`2台が同時に使い始めて、どの順番で届いても、同じまとまりを選ぶ：${title}`, async (t) => {
    let split = 0;
    for (const [i, order] of orders(turns, turns).entries()) {
      // まとまりが残らないように、順番ごとに新しいサーバー
      await t.test(order, async (t) => {
        const s = await site(t);
        const [ra, rb] = [await relay(t, () => s.url), await relay(t, () => s.url)];
        const [one, two] = [await s.pc(`one${i}`, ra.url), await s.pc(`two${i}`, rb.url)];
        // 次の登録番号を出すと前のものは使えないので、1台目の登録が済んでから出す（はじめの同期で止まる）
        const a = setting(one, ra, s.code(), ...more);
        await until(
          () => '1台目の同期が来ない',
          () => ra.held.length > 0,
        );
        const runs = { a, b: setting(two, rb, s.code(), ...more) };
        for (const who of order) await step(runs[who as 'a' | 'b']);
        assert.equal(await finish(runs.a), 'ok');
        assert.equal(await finish(runs.b), 'ok');
        if (s.groups().length > 1 + more.length) split++;
        assert.equal(chosen(two), chosen(one));
        // あとから始める端末と、もう一度呼んだ端末も同じ
        const three = await s.pc(`three${i}`);
        await three.ok('setup', s.code(), ...more);
        assert.equal(chosen(three), chosen(one));
        const before = chosen(two);
        assert.equal(await finish(setting(two, rb, 'used', ...more)), 'ok');
        assert.equal(chosen(two), before);
      });
    }
    assert.ok(split > 0, '2台とも作る順番を通っていない');
  });
}

test('使い始める途中で返事が届かなくても、もう一度呼べば、もう1台と同じまとまりになる', async (t) => {
  // 作る前の確認、作る書き込み、「家族」の確認、「家族」を作る書き込み
  for (const at of [1, 2, 3, 4]) {
    await t.test(`${at} 回目の同期`, async (t) => {
      const s = await site(t);
      const via = await relay(t, () => s.url);
      const [one, two] = [await s.pc('one', via.url), await s.pc('two')];
      via.cut.at = at;
      const first = setting(one, via, s.code(), 'family');
      assert.match(await finish(first), /^error offline/);
      await two.ok('setup', s.code(), 'family');
      assert.equal(await finish(setting(one, via, 'used', 'family')), 'ok');
      assert.equal(chosen(one), chosen(two));
    });
  }
});

test('使い始めたあとは、別の人や別のサーバーとしてはつながらない', async (t) => {
  const s = await site(t);
  const one = await s.pc('one');
  await one.begin(s.code());
  writeFileSync(one.path('a'), 'a');
  await synced([one]);
  await one.ok('quit');
  const before = one.files();
  const config = (): string => readFileSync(join(one.base, 'data', 'config'), 'utf8');
  const kept = config();
  const forget = (): void => rmSync(join(one.base, 'data', 'cloud'), { recursive: true });

  // 違う URL（同じサーバーの別の呼び方）には、番号を使わない
  forget();
  const code = s.code();
  assert.match(await one.program.ask('setup-at', s.url.replace('127.0.0.1', 'localhost'), code), /^error 別のサーバー/);
  assert.equal(config(), kept);
  // 登録がないだけなら、同じ人の番号で続けられる。その番号はまだ使える
  await one.ok('setup', code);
  assert.equal(config(), kept);
  assert.deepEqual(s.groups(), ['private']);
  await one.ok('run');
  await synced([one]);
  assert.deepEqual(one.files(), before);
  await one.ok('quit');

  // 登録を外されたあとの登録し直し
  for (const line of cli(s.db, 'device', 'list').split('\n')) cli(s.db, 'device', 'remove', line.split('\t')[0]!);
  await one.ok('setup', s.code());

  forget();
  // 記録がない間に置いたもの
  writeFileSync(one.path('b'), 'b');
  const changed = one.files();
  const devices = (): string => cli(s.db, 'device', 'list');
  const listed = devices();
  const other = cli(s.db, 'person', 'add', 'two');
  for (let i = 0; i < 2; i++) {
    assert.match(await one.program.ask('setup', cli(s.db, 'code', other), 'family'), /^error 別の人/);
    assert.equal(config(), kept);
    assert.deepEqual(one.files(), changed);
    assert.deepEqual(s.groups(), ['private']);
    assert.equal(devices(), listed, '違う人の端末を残さない');
  }

  // 正しい番号で、続きからそろう
  await one.begin(s.code());
  const two = await s.pc('two');
  await two.begin(s.code());
  await synced([one, two]);
  assert.equal(config(), kept);
  assert.deepEqual(two.files(), changed);
});

test('送れていない変更があるときに違う人の番号を入れても、正しい番号で続ければ届く', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await two.begin(s.code());
  writeFileSync(one.path('a'), 'a');
  await synced([one, two]);
  await two.ok('quit');

  await s.stop();
  await one.shows('Stopped(Offline)');
  writeFileSync(one.path('a'), 'edited');
  writeFileSync(one.path('b'), 'b');
  const records = side(join(one.base, 'data', 'cloud', 'cloud.db'));
  const pending = (): number => records.get<{ n: number }>('SELECT count(*) AS n FROM outbox')!.n;
  await until(
    () => '送れていない変更ができない',
    () => pending() > 0,
    () => one.ok('later', 40_000),
  );
  await one.ok('quit');
  const count = pending();
  const changed = one.files();
  await s.start();
  for (const line of cli(s.db, 'device', 'list').split('\n')) cli(s.db, 'device', 'remove', line.split('\t')[0]!);

  // 前からある登録の記録は外さないので、違う人の番号は、登録の所で断られる
  const other = cli(s.db, 'person', 'add', 'two');
  assert.match(await one.program.ask('setup', cli(s.db, 'code', other)), /^error wrong_person/);
  assert.equal(pending(), count);
  assert.deepEqual(one.files(), changed);

  await one.begin(s.code());
  await two.begin(s.code());
  await synced([one, two]);
  assert.deepEqual(two.files(), changed);
});

test('違う人の登録が残っていたら、setup も run も何も通信しない', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  writeFileSync(one.path('a'), 'a');
  await synced([one]);
  await one.ok('quit');
  await two.begin(cli(s.db, 'code', cli(s.db, 'person', 'add', 'two')));
  await synced([two]);
  await two.ok('quit');
  // 外せなかった登録が残った形にする
  const records = (pc: Pc): string => join(pc.base, 'data', 'cloud');
  rmSync(records(one), { recursive: true });
  cpSync(records(two), records(one), { recursive: true });

  // サーバーの代わりに、つなぎに来た数だけを数える
  const port = Number(new URL(s.url).port);
  await s.stop();
  let connections = 0;
  const listener = createServer((socket) => {
    connections++;
    socket.destroy();
  });
  await once(listener.listen(port, '127.0.0.1'), 'listening');
  t.after(() => void listener.close());

  assert.match(await one.program.ask('setup', 'used'), /^error 別の人/);
  assert.equal(connections, 0);
  writeFileSync(one.path('b'), 'b');
  await one.ok('run');
  await one.shows('Stopped(Unregistered)');
  await sleep(2000);
  assert.equal(connections, 0);
  await one.ok('quit');
});

test('通信の合図だけで、見直す前に「同期済み」を下げる', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.ok('setup', s.code());
  // 合図から見直すまでが 3 秒
  await one.ok('run', 'slow');
  await two.begin(s.code());
  // synced() は時計を進めて合図を出し続けるので、ここでは使わない
  await one.shows('Synced');
  await two.shows('Synced');
  await sleep(4000);
  const { status, looks } = await one.state();
  assert.equal(status, 'Synced');
  writeFileSync(two.path('a'), 'a');
  await one.shows('Checking');
  assert.equal(one.last.looks, looks, '見直す前');
  await one.shows('Synced');
  assert.deepEqual(Object.keys(one.files()), ['a']);
});

test('通信のスレッドが止まっても作り直して続く。登録が外れても、フォルダは変えない', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await two.begin(s.code());
  writeFileSync(one.path('a'), 'a');
  await synced([one, two]);

  await one.ok('die', 'break');
  await one.shows('Stopped(Restarting)');
  writeFileSync(one.path('b'), 'b');
  await synced([one, two]);
  assert.deepEqual(Object.keys(two.files()), ['a', 'b']);

  const device = cli(s.db, 'device', 'list').split('\n').map((line) => line.split('\t')[0]!);
  for (const id of device) cli(s.db, 'device', 'remove', id);
  await one.shows('Stopped(Unregistered)');
  await one.history();
  const before = one.files();
  writeFileSync(one.path('c'), 'c');
  await sleep(2000);
  // フォルダが変わっても、途中も含めて、ほかの様子にならない
  assert.equal(await one.history(), '');
  assert.equal((await one.state()).status, 'Stopped(Unregistered)');
  assert.deepEqual(one.files(), { ...before, c: createHash('sha256').update('c').digest('hex') });
});

test('サーバーの置き場がいっぱいなら、そう言う。空けば、何もしなくてもそろう', async (t) => {
  // 全部で 1000 バイトまで預かるサーバー
  const s = await site(t, { EISCLOUD_FILES_GB: '0.000001' });
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await two.begin(s.code());
  await synced([one, two]);

  writeFileSync(one.path('big'), randomBytes(2000));
  await one.shows('Stopped(ServerFull)');
  // 入るものは、続けて送る。送れていないものがある間は、様子は変わらない
  writeFileSync(one.path('small'), 's');
  await until(
    () => `届かない：${Object.keys(two.files()).join(',')}`,
    () => Object.keys(two.files()).includes('small'),
  );
  await one.shows('Stopped(ServerFull)');
  assert.deepEqual(Object.keys(two.files()), ['small']);

  await s.stop();
  await s.start({ EISCLOUD_FILES_GB: '1' });
  // フォルダにも時計にも触らない
  await until(
    () => `そろわない：${one.last.status} ${two.last.status} ${Object.keys(two.files()).join(',')}`,
    async () => (await one.state()).status === 'Synced' && (await two.state()).status === 'Synced' && Object.keys(two.files()).length === 2,
  );
  assert.deepEqual(two.files(), one.files());

  // 送るのをやめたファイルの印は、数えない。いっぱいになったあと、本人が入る大きさに直した
  await s.stop();
  await s.start({ EISCLOUD_FILES_GB: '0.000004' });
  writeFileSync(one.path('huge'), randomBytes(5000));
  await one.shows('Stopped(ServerFull)');
  writeFileSync(one.path('huge'), 'now small');
  await synced([one, two]);
  await one.ok('quit');
  await two.ok('quit');
});

/** 止めたあと。時計を進めてフォルダの合図を出しても、見直さず、様子も変わらない */
async function still(pc: Pc): Promise<void> {
  await pc.shows('Paused');
  await pc.history();
  const { looks } = await pc.state();
  for (let i = 0; i < 3; i++) {
    await pc.ok('later', 120_000);
    await sleep(700);
  }
  assert.equal((await pc.state()).looks, looks);
  assert.equal(await pc.history(), '');
}

test('止めている間は届かず、受け取らない。開き直しても止まったままで、再開するとそろう', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await two.begin(s.code());
  for (const name of ['edit', 'remove']) writeFileSync(one.path(name), name);
  await synced([one, two]);

  await one.ok('pause');
  await one.shows('Paused');
  writeFileSync(one.path('edit'), 'edited while paused');
  rmSync(one.path('remove'));
  writeFileSync(one.path('mine'), 'mine');
  writeFileSync(two.path('theirs'), 'theirs');
  await synced([two]);
  await still(one);
  assert.deepEqual(Object.keys(one.files()), ['edit', 'mine']);
  assert.deepEqual(Object.keys(two.files()), ['edit', 'remove', 'theirs']);

  // 終了して開き直しても、本人が押すまで止まったまま
  await one.ok('quit');
  assert.ok(existsSync(join(one.base, 'data', 'paused')));
  await one.ok('run');
  await still(one);
  assert.deepEqual(Object.keys(two.files()), ['edit', 'remove', 'theirs']);

  // 閉じていた間の変更と同じに扱う。消したものは、待ってから送る
  await one.ok('resume');
  await until(
    () => `消した分が届かない：${Object.keys(two.files()).join(',')}`,
    () => !existsSync(two.path('remove')),
    () => one.ok('later', 40_000),
  );
  await synced([one, two]);
  assert.deepEqual(Object.keys(two.files()), ['edit', 'mine', 'theirs']);
  assert.equal(readFileSync(two.path('edit'), 'utf8'), 'edited while paused');
  assert.ok(!existsSync(join(one.base, 'data', 'paused')));
  await one.ok('quit');
  await two.ok('quit');
});

test('続けて押しても、最後に押したほうになる。片づけの途中で終了しても、止まったまま開く', async (t) => {
  const s = await site(t);
  const one = await s.pc('one');
  await one.begin(s.code());
  await synced([one]);
  for (const word of ['pause', 'resume', 'pause', 'resume', 'pause']) await one.ok(word);
  await still(one);
  for (const word of ['resume', 'pause', 'resume']) await one.ok(word);
  await synced([one]);
  await sleep(1000);
  assert.equal((await one.state()).status, 'Synced');

  await one.ok('pause');
  await one.ok('quit');
  // 終了が先に効いたら、押した分は書かれていない。どちらでも、開き直した様子はファイルのとおり
  const kept = existsSync(join(one.base, 'data', 'paused'));
  await one.ok('run');
  await one.shows(kept ? 'Paused' : 'Synced');
  await one.ok('pause');
  await one.shows('Paused');
  await one.ok('quit');
  await one.ok('run');
  await one.shows('Paused');
  await one.ok('quit');
});

test('つながらない間にも止められる', async (t) => {
  const s = await site(t);
  const one = await s.pc('one');
  await one.begin(s.code());
  await synced([one]);
  await s.stop();
  await one.shows('Stopped(Offline)');
  await one.ok('pause');
  await still(one);
  await s.start();
  await still(one);
  await one.ok('resume');
  await synced([one]);
  await one.ok('quit');
});

test('答えていない質問は、再開したあとにまた聞く。押した答えは、止める前に渡る', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await two.begin(s.code());
  const names = Array.from({ length: 20 }, (_, i) => `f${String(i).padStart(2, '0')}`);
  for (const name of names) writeFileSync(one.path(name), name);
  await synced([one, two]);
  for (const name of names.slice(0, 14)) rmSync(one.path(name));
  const asked = (): Promise<void> =>
    until(
      () => `聞かれない：${one.last.status}`,
      async () => (await one.state()).questions !== '-',
    );
  await asked();
  const question = one.last.questions;

  // 答えずに止めて、開き直す
  await one.ok('pause');
  await one.shows('Paused');
  await one.ok('quit');
  await one.ok('run');
  await one.shows('Paused');
  assert.equal((await one.state()).questions, '-');
  await one.ok('resume');
  await asked();
  assert.equal(one.last.questions, question);

  // 答えた直後に止める。開き直しても聞き直さないので、答えは記録に入っている
  await one.ok('answer', question.split(':')[0]!, 'restore');
  await one.ok('pause');
  await one.shows('Paused');
  await one.ok('quit');
  await one.ok('run');
  await one.shows('Paused');
  await one.ok('resume');
  await synced([one, two]);
  assert.equal(one.last.questions, '-');
  assert.deepEqual(Object.keys(one.files()), names);
  assert.deepEqual(Object.keys(two.files()), names);
});

test('送っている途中で止めても、再開すると中身が届く', async (t) => {
  const s = await site(t);
  const [one, two] = [await s.pc('one'), await s.pc('two')];
  await one.begin(s.code());
  await two.begin(s.code());
  await synced([one, two]);
  const big = randomBytes(9 * MB + 5);
  await one.ok('die', 'stall');
  writeFileSync(one.path('big.bin'), big);
  await until(
    () => '送る途中にならない',
    async () => (await one.program.ask('stalled')) === 'true',
    () => one.ok('later', 40_000),
  );
  await one.ok('pause');
  await still(one);
  assert.deepEqual(Object.keys(two.files()), []);
  await one.ok('resume');
  await synced([one, two]);
  assert.ok(readFileSync(one.path('big.bin')).equals(big));
  assert.ok(readFileSync(two.path('big.bin')).equals(big));
  await one.ok('quit');
  await two.ok('quit');
});

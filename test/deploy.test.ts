import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { BIN, KEY_FILE, children, cli, kill, serve } from './process.ts';

// deploy/ の、定期の控えと通知。systemd の代わりに、同じ順番でコマンドを呼ぶ。本当に置いて動かすのは test/install.sh（CI だけ）
const DEPLOY = join(import.meta.dirname, '../deploy');
const SCRIPT = join(DEPLOY, 'eiscloud-backup');
const dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
after(() => {
  for (const c of children) c.kill('SIGKILL');
  rmSync(dir, { recursive: true, force: true });
});
const DAY = 86_400;

function place(name: string) {
  const root = join(dir, name);
  const [state, to, log, notify] = [join(root, 'state'), join(root, 'ひみつの置き場所'), join(root, 'log'), join(root, 'notify')];
  for (const d of [state, to]) mkdirSync(d, { recursive: true });
  // 呼ばれたことを1行に残す。broken があれば、届かなかったことにする
  writeFileSync(notify, `#!/bin/sh\n[ ! -e '${root}/broken' ] || exit 1\nprintf '%s|%s|%s\\n' "$#" "$1" "$2" >>'${log}'\n`, { mode: 0o700 });
  const db = join(root, 'data', 'a.db');
  const env = (more: NodeJS.ProcessEnv): NodeJS.ProcessEnv => ({ ...process.env, EISCLOUD_BIN: BIN, EISCLOUD_DB: db, EISCLOUD_BACKUP_STATE: state, EISCLOUD_NOTIFY: notify, ...more });
  const call = (args: string[], more: NodeJS.ProcessEnv = {}) => {
    const r = spawnSync(SCRIPT, args, { env: env(more), encoding: 'utf8' });
    return { code: r.status, out: r.stdout, err: r.stderr };
  };
  let seen = 0;
  return {
    root, state, to, db, call,
    set: (file: string, text: string) => writeFileSync(join(state, file), `${text}\n`),
    get: (file: string) => readFileSync(join(state, file), 'utf8').trim(),
    night: (more: NodeJS.ProcessEnv = {}) => call(['run', to], more),
    /** 見て、新しく届いた通知を返す */
    watch: (more: NodeJS.ProcessEnv = {}, code = 0): string[] => {
      assert.equal(call(['watch'], more).code, code);
      const all = existsSync(log) ? readFileSync(log, 'utf8').trimEnd().split('\n') : [];
      const fresh = all.slice(seen);
      seen = all.length;
      return fresh;
    },
  };
}
/** 1回だけ起動して、控えられる形にする */
const begin = async (db: string): Promise<void> => kill((await serve(db)).child, 'SIGTERM');

test('つながっていない置き場所には書かない。通知は、同じ失敗では1回だけで、直ったら1回だけ伝える', async () => {
  const p = place('a');
  await begin(p.db);
  // つながっていない：つなぐ先の空のフォルダだけが見えている
  assert.equal(p.night().code, 1);
  assert.deepEqual(readdirSync(p.to), []);
  assert.equal(p.get('state'), 'not_prepared');
  assert.deepEqual(p.watch(), ['2|failed|eiscloud の控えを取れませんでした（not_prepared）']);
  for (let n = 0; n < 3; n++) {
    p.night();
    assert.deepEqual([...p.watch(), ...p.watch()], []);
  }
  assert.deepEqual(readdirSync(p.to), []);

  // 違う失敗は、1回だけ伝える。前の失敗に戻っても、鳴らさない
  p.night({ EISCLOUD_BACKUP_KEY: join(p.root, 'none') });
  assert.deepEqual(p.watch(), ['2|failed|eiscloud の控えを取れませんでした（no_key）']);
  p.night();
  assert.deepEqual(p.watch(), []);

  cli(p.db, 'backup', p.to, '--new');
  const ok = p.night();
  assert.deepEqual([ok.code, (JSON.parse(ok.out) as { ok: boolean }).ok, p.get('state')], [0, true, 'ok']);
  assert.deepEqual([...p.watch(), ...p.watch()], ['2|recovered|eiscloud の控えが、また取れるようになりました']);
  p.night();
  assert.deepEqual(p.watch(), []);

  // 直ったあとの失敗は、同じ種類でも、また伝える
  rmSync(p.to, { recursive: true });
  mkdirSync(p.to);
  p.night();
  assert.equal(p.watch().length, 1);
  assert.deepEqual(readdirSync(p.to), []);
  for (const f of readdirSync(p.state)) assert.equal(statSync(join(p.state, f)).mode & 0o077, 0, f);
});

test('決めた日数より長く取れていなければ、失敗の記録がなくても、1回だけ伝える', () => {
  const p = place('b');
  const now = Math.floor(Date.now() / 1000);
  assert.deepEqual([...p.watch(), ...p.watch()], ['2|failed|eiscloud の控えが、まだ一度も取れていません']);
  p.set('state', 'ok');
  p.set('ok_at', String(now - 3 * DAY + 60));
  assert.deepEqual(p.watch(), ['2|recovered|eiscloud の控えが、また取れるようになりました']);
  p.set('ok_at', String(now - 3 * DAY - 60));
  assert.deepEqual([...p.watch(), ...p.watch()], ['2|failed|eiscloud の控えが、3日より長く取れていません']);
  // 日数は変えられる
  assert.equal(p.watch({ EISCLOUD_BACKUP_LATE_DAYS: '5' }).length, 1);
  // 時計が進んでいたときの記録を信じて、黙ったままにならない
  p.set('ok_at', String(now + 400 * DAY));
  assert.equal(p.watch().length, 1);

});

test('失敗を伝えたあとで、控えが動かなくなったら、それも伝える。直らなければ、7日ごとにもう一度伝える', () => {
  const now = Math.floor(Date.now() / 1000);
  for (const kind of ['not_prepared', 'incomplete']) {
    const p = place(`c-${kind}`);
    p.set('state', kind);
    p.set('ran_at', String(now - DAY));
    p.set('ok_at', String(now - 9 * DAY));
    assert.deepEqual([p.watch().length, p.watch().length], [1, 0]);
    // timer が止まった：記録は、伝えた失敗のまま変わらない
    p.set('ran_at', String(now - 3 * DAY - 60));
    const stopped = '2|failed|eiscloud の控えが、失敗したあと、3日より長く動いていません';
    assert.deepEqual([...p.watch(), ...p.watch()], [stopped]);
    p.set('told_at', String(now - 6 * DAY));
    assert.deepEqual(p.watch(), []);
    for (let n = 0; n < 3; n++) {
      p.set('told_at', String(now - 7 * DAY + 60));
      assert.deepEqual([...p.watch(), ...p.watch()], [`${stopped}。前にも伝えましたが、まだ直っていません`]);
    }
  }
  // 毎晩動いていて、同じ失敗が続くとき。何日おきかは変えられる
  const q = place('c');
  q.night();
  assert.equal(q.watch().length, 1);
  q.set('told_at', String(now - 7 * DAY));
  assert.deepEqual(q.watch({ EISCLOUD_BACKUP_REMIND_DAYS: '30' }), []);
  q.night();
  assert.deepEqual([...q.watch(), ...q.watch()], ['2|failed|eiscloud の控えを取れませんでした（not_prepared）。前にも伝えましたが、まだ直っていません']);
});

test('日数の設定や、記録の時刻が読めなくても、通知は止まらない', () => {
  const now = Math.floor(Date.now() / 1000);
  // 8日と10日は、頭に 0 が付いていてもそのまま。ほかは、既定の3日と7日
  for (const [n, [text, late]] of ([['08', 8], ['010', 10], ['x', 3], ['-1', 3], ['1.5', 3], ['0', 3], ['3 日', 3], ['99999999999999999999', 3]] as const).entries()) {
    const p = place(`g${n}`);
    const more = { EISCLOUD_BACKUP_LATE_DAYS: text, EISCLOUD_BACKUP_REMIND_DAYS: text };
    p.set('state', 'ok');
    p.set('ok_at', String(now - late * DAY + 60));
    assert.deepEqual(p.watch(more), [], text);
    p.set('ok_at', String(now - late * DAY - 60));
    const said = `2|failed|eiscloud の控えが、${late}日より長く取れていません`;
    assert.deepEqual([...p.watch(more), ...p.watch(more)], [said], text);
    const remind = late === 3 ? 7 : late;
    p.set('told_at', String(now - (remind - 1) * DAY));
    assert.deepEqual(p.watch(more), [], text);
    p.set('told_at', String(now - remind * DAY));
    assert.deepEqual(p.watch(more), [`${said}。前にも伝えましたが、まだ直っていません`], text);
  }
  for (const [n, broken] of ['08', '0', '-5', '99999999999999999999'].entries()) {
    const p = place(`h${n}`);
    p.set('state', 'ok');
    p.set('ok_at', broken);
    assert.equal(p.watch().length, 1, broken);
  }
});

test('記録が壊れていても、黙らず、その中身を通知に入れない。記録を書けなくても、控えは取る', async () => {
  const now = String(Math.floor(Date.now() / 1000));
  for (const [n, broken] of ['ひみつ / 中身', '\nok', 'a\nb'].entries()) {
    const p = place(`f${n}`);
    p.set('state', broken);
    p.set('ran_at', now);
    assert.deepEqual([...p.watch(), ...p.watch()], ['2|failed|eiscloud の控えのコマンドが、結果を出さずに終わりました']);
  }
  const p = place('f');
  await begin(p.db);
  cli(p.db, 'backup', p.to, '--new');
  const r = p.night({ EISCLOUD_BACKUP_STATE: join(p.root, 'none') });
  assert.equal((JSON.parse(r.out) as { ok: boolean }).ok, true);
  assert.notEqual(r.code, 0);
});

test('通知が届かなかったら、伝えたことにせず、次に試す。通知のコマンドがなければ失敗にする', () => {
  const p = place('d');
  p.set('state', 'stalled');
  p.set('ran_at', String(Math.floor(Date.now() / 1000)));
  writeFileSync(join(p.root, 'broken'), '');
  assert.deepEqual(p.watch({}, 1), []);
  assert.deepEqual(p.watch({ EISCLOUD_NOTIFY: '' }, 1), []);
  assert.deepEqual(p.watch({ EISCLOUD_NOTIFY: join(p.root, 'none') }, 1), []);
  rmSync(join(p.root, 'broken'));
  assert.equal(p.watch().length, 1);
  p.set('state', 'ok');
  p.set('ok_at', String(Math.floor(Date.now() / 1000)));
  writeFileSync(join(p.root, 'broken'), '');
  assert.deepEqual(p.watch({}, 1), []);
  rmSync(join(p.root, 'broken'));
  assert.deepEqual(p.watch(), ['2|recovered|eiscloud の控えが、また取れるようになりました']);
});

test('通知と記録に、中身、場所、鍵を入れない。途中で止まったことと、結果のない終わり方も伝える', () => {
  const p = place('e');
  const fake = (body: string, code = 1): NodeJS.ProcessEnv => {
    const bin = join(p.root, 'fake');
    writeFileSync(bin, `#!/bin/sh\n${body}\nexit ${code}\n`, { mode: 0o700 });
    return { EISCLOUD_BIN: bin };
  };
  const line = (error: string, saved = false, path = '') =>
    `printf '%s\\n' '{"event":"backup","ok":false,"saved":${saved},"error":${error},"strange":{"kind":"link","path":"${path}"}}'`;
  const said: string[] = [];
  const next = (more: NodeJS.ProcessEnv): string => {
    p.night(more);
    const got = p.watch();
    assert.equal(got.length, 1);
    said.push(got[0]!, p.get('state'), p.get('told'));
    return p.get('state');
  };
  assert.equal(next(fake(line('"strange"', false, 'files/ひみつ\\",\\"error\\":\\"ひみつ'))), 'strange');
  assert.equal(next(fake(line('null', true, 'ひみつ'))), 'incomplete');
  assert.equal(next(fake("echo 'ひみつ' >&2")), 'crashed');
  // 知らない形の種類は、そのまま残さない（もう伝えた種類になるので、鳴らない）
  p.night(fake(line('"ひみつの/場所"')));
  assert.deepEqual([p.get('state'), p.watch()], ['crashed', []]);
  assert.equal(next(fake('kill -9 $PPID')), 'not_finished');
  for (const text of said) assert.doesNotMatch(text, /ひみつ|\//);
  assert.ok(!said.join().includes(readFileSync(KEY_FILE, 'utf8').trim()));
});

test('ユニットの見本に、書き間違いや、知らない項目がない', (t) => {
  if (spawnSync('systemd-analyze', ['--version']).status !== 0) return t.skip('systemd がない');
  const units = join(dir, 'units');
  cpSync(DEPLOY, units, { recursive: true });
  const names = readdirSync(units).filter((n) => /\.(service|timer)$/.test(n));
  assert.equal(names.length, 6);
  for (const name of names) {
    // まだ置いていないので、実行ファイルの場所だけを、いまあるものに替える
    const text = readFileSync(join(units, name), 'utf8');
    writeFileSync(join(units, name), text.replaceAll('/usr/local/lib/eiscloud/eiscloud-backup', SCRIPT).replaceAll('/usr/local/bin/eiscloud', BIN).replaceAll(/\/etc\/eiscloud\/(before|after)$/gm, '/bin/true'));
  }
  mkdirSync(join(units, 'relay.service.d'));
  cpSync(join(units, 'relay.conf'), join(units, 'relay.service.d/eiscloud.conf'));
  writeFileSync(join(units, 'relay.service'), '[Service]\nExecStart=/bin/true\n');
  const paths = [...names, 'relay.service'].map((n) => join(units, n));
  const r = spawnSync('systemd-analyze', ['verify', '--man=no', ...paths], { encoding: 'utf8' });
  // この機械に前からある、ほかのユニットのことは見ない
  const about = r.stderr.split('\n').filter((l) => l.includes(units) || /eiscloud|relay/.test(l));
  assert.deepEqual(about, []);
  // sh の書き間違い
  execFileSync('sh', ['-n', SCRIPT]);
});

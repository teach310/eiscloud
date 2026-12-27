import { mkdirSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { LIMITS, isPersonId } from '../shared/protocol.ts';
import { Accounts } from './accounts.ts';
import { Db } from './db.ts';
import { listen } from './http.ts';

const USAGE = `使い方: npm run cli -- <コマンド>

  serve                                サーバーを動かす
  person add <名前> [--admin] [--id ID] 人を足す（--admin は、番号の発行と端末の管理ができる持ち主）
  person list                          人の一覧
  code <人のID>                        端末の登録番号を発行する（10分間、1回だけ使える）
  device list                          端末の一覧
  device remove <端末のID>             端末を外す

環境変数
  EISCLOUD_DB    データベースの場所（既定 ./data/eiscloud.db）
  EISCLOUD_HOST  待ち受ける場所（既定 127.0.0.1）
  EISCLOUD_PORT  ポート（既定 8787）`;

process.umask(0o077);

const dbPath = resolve(process.env['EISCLOUD_DB'] ?? 'data/eiscloud.db');
const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: { admin: { type: 'boolean', default: false }, id: { type: 'string' } },
});
const [command, sub, arg] = positionals;

function fail(message: string): never {
  console.error(message);
  process.exit(1);
}

/** サーバーが動いている間に使ってもよいように、世代を進めない開き方をする */
function withAccounts(fn: (a: Accounts) => void): void {
  const db = new Db(dbPath);
  try {
    fn(new Accounts(db, Date.now));
  } finally {
    db.close();
  }
}

mkdirSync(dirname(dbPath), { recursive: true });

if (command === 'serve') {
  const host = process.env['EISCLOUD_HOST'] || '127.0.0.1';
  const port = Number(process.env['EISCLOUD_PORT'] || 8787);
  if (!Number.isInteger(port) || port < 0 || port > 65535) fail('EISCLOUD_PORT が正しくありません');
  const running = await listen({ db: dbPath, host, port, log: (e) => console.log(JSON.stringify({ at: new Date().toISOString(), ...e })) });
  console.log(JSON.stringify({ event: 'listening', port: running.port }));
  let stopping = false;
  for (const signal of ['SIGINT', 'SIGTERM'] as const) {
    process.on(signal, () => {
      if (stopping) return;
      stopping = true;
      setTimeout(() => process.exit(0), 5000).unref();
      void running.close().then(() => process.exit(0));
    });
  }
} else if (command === 'person' && sub === 'add' && arg) {
  if (arg.length > LIMITS.nameChars) fail('名前が長すぎます');
  if (values.id !== undefined && !isPersonId(values.id)) fail('ID の形が正しくありません');
  withAccounts((a) => console.log(a.addPerson(arg, values.admin, values.id).id));
} else if (command === 'person' && sub === 'list') {
  withAccounts((a) => a.people().forEach((p) => console.log(`${p.id}\t${p.name}${p.admin ? '\t持ち主' : ''}`)));
} else if (command === 'code' && sub) {
  withAccounts((a) => console.log(a.issueCode(sub)?.code ?? fail('その ID の人はいません')));
} else if (command === 'device' && sub === 'list') {
  withAccounts((a) => a.devices(null).forEach((d) => console.log(`${d.id}\t${d.person}\t${d.name}`)));
} else if (command === 'device' && sub === 'remove' && arg) {
  withAccounts((a) => (a.removeDevice(arg, null) ? console.log('外しました') : fail('その ID の端末はありません')));
} else {
  fail(USAGE);
}

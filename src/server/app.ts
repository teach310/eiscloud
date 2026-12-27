import { LIMITS, isGroupId, isItemId, isPersonId, type MeResponse, type RecoverRequest, type SyncRequest } from '../shared/protocol.ts';
import { Accounts, type Caller } from './accounts.ts';
import { Db, type RandomBytes, secureRandom } from './db.ts';
import { Room } from './room.ts';

export interface Reply {
  status: number;
  body: unknown;
}

/** 登録のない相手には、道があるかどうかも含めて、いつもこれだけを返す */
export const UNAUTHORIZED: Reply = { status: 401, body: { error: 'unauthorized' } };
export const BAD_REQUEST: Reply = { status: 400, body: { error: 'bad_request' } };
const FORBIDDEN: Reply = { status: 403, body: { error: 'forbidden' } };
const NOT_FOUND: Reply = { status: 404, body: { error: 'not_found' } };
const THROTTLED: Reply = { status: 429, body: { error: 'try_later' } };

type Json = Record<string, unknown>;
const isObject = (v: unknown): v is Json => typeof v === 'object' && v !== null && !Array.isArray(v);
const isName = (v: unknown): v is string => typeof v === 'string' && v.trim() !== '' && v.length <= LIMITS.nameChars;
const isCursor = (v: unknown): v is number | null => v === null || (typeof v === 'number' && Number.isSafeInteger(v));
/** 目印（uid）が壊れた変更は、結果を返す先が分からないので、全体を断る。ほかのおかしさは1件ごとに invalid で返す */
const isOpList = (v: unknown): boolean =>
  Array.isArray(v) && v.length <= LIMITS.opsPerRequest && v.every((o) => isObject(o) && isItemId(o['uid']));
const isObjectList = (v: unknown): v is Json[] =>
  Array.isArray(v) && v.length <= LIMITS.opsPerRequest && v.every(isObject);

/** HTTP を知らない、窓口の本体 */
export class App {
  readonly db: Db;
  readonly accounts: Accounts;
  readonly room: Room;

  constructor(dbPath: string, now: () => number = Date.now, random: RandomBytes = secureRandom) {
    this.db = new Db(dbPath);
    this.accounts = new Accounts(this.db, now, random);
    this.room = new Room(this.db, now, random);
  }

  /** Authorization ヘッダーの鍵だけで決める。Tailscale などが付ける名乗りのヘッダーは見ない */
  caller(authorization: string | undefined): Caller | null {
    const key = /^Bearer ([A-Za-z0-9_-]{43})$/.exec(authorization ?? '')?.[1];
    return key ? this.accounts.authenticate(key) : null;
  }

  register(b: unknown): Reply {
    if (!isObject(b) || typeof b['code'] !== 'string' || b['code'].length > 32 || !isName(b['name'])) return UNAUTHORIZED;
    const r = this.accounts.register(b['code'], b['name']);
    if (r === 'throttled') return THROTTLED;
    return r === 'bad_code' ? UNAUTHORIZED : { status: 200, body: r };
  }

  handle(route: string, caller: Caller, b: unknown): Reply {
    if (!isObject(b)) return BAD_REQUEST;
    const tab = b['tab'] ?? null;
    if (tab !== null && !isItemId(tab)) return BAD_REQUEST;
    const me = tab === null ? caller : { ...caller, screen: `${caller.device}/${tab}` };
    const ok = (body: unknown): Reply => ({ status: 200, body });
    switch (route) {
      case '/v1/sync': {
        const { token, now, ops } = b;
        if ((token !== null && typeof token !== 'string') || typeof now !== 'number' || !Number.isFinite(now) || !isOpList(ops)) return BAD_REQUEST;
        const r = this.room.sync(me, b as unknown as SyncRequest);
        return r ? ok(r) : BAD_REQUEST;
      }
      case '/v1/recover': {
        if (typeof b['token'] !== 'string' || !isObjectList(b['groups']) || !isObjectList(b['items']) || !isObjectList(b['drop']) || !isCursor(b['list'])) return BAD_REQUEST;
        const r = this.room.recover(me, b as unknown as RecoverRequest);
        return r ? ok(r) : { status: 409, body: { error: 'not_rewound' } };
      }
      case '/v1/history': {
        const before = b['before'] ?? null;
        if (!isGroupId(b['group']) || !isItemId(b['id']) || !isCursor(before)) return BAD_REQUEST;
        return ok(this.room.history(me, b['group'], b['id'], before));
      }
      case '/v1/trash': {
        const before = b['before'] ?? null;
        return isCursor(before) ? ok(this.room.trash(me, before)) : BAD_REQUEST;
      }
      case '/v1/me': {
        const people = this.accounts.people().map(({ id, name }) => ({ id, name }));
        return ok({ person: me.person, device: me.device, admin: me.admin, people } satisfies MeResponse);
      }
      case '/v1/devices':
        return ok({ devices: this.accounts.devices(me.admin ? null : me.person) });
      case '/v1/devices/remove': {
        if (!isPersonId(b['device'])) return BAD_REQUEST;
        return this.accounts.removeDevice(b['device'], me.admin ? null : me.person) ? ok({}) : NOT_FOUND;
      }
      case '/v1/people/add': {
        if (!me.admin) return FORBIDDEN;
        return isName(b['name']) ? ok(this.accounts.addPerson(b['name'], false)) : BAD_REQUEST;
      }
      case '/v1/codes': {
        if (!me.admin) return FORBIDDEN;
        if (!isPersonId(b['person'])) return BAD_REQUEST;
        const code = this.accounts.issueCode(b['person']);
        return code ? ok(code) : NOT_FOUND;
      }
      default:
        return NOT_FOUND;
    }
  }

  close(): void {
    this.db.close();
  }
}

/** ログに書いてよい道の名前。知らない道は書かない（URL に何が入っているか分からないため） */
export const ROUTES: ReadonlySet<string> = new Set([
  '/v1/register', '/v1/sync', '/v1/recover', '/v1/history', '/v1/trash', '/v1/me', '/v1/devices', '/v1/devices/remove',
  '/v1/people/add', '/v1/codes',
]);

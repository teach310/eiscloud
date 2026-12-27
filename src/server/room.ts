import {
  type DeleteOp, type GroupRow, type HistoryResponse, type ItemRow, KEEP_MS, LIMITS, type Op, type OpResult,
  type OpStatus, type PutOp, type RecoverGroup, type RecoverItem, type RecoverRequest, type RecoverResponse,
  type Row, type Scope, type ShareOp, type SyncRequest, type SyncResponse, type TrashResponse, type VersionRow, encodeData, isGroupId, isItemId,
  isScope, isService, ownerOf,
} from '../shared/protocol.ts';
import type { Caller } from './accounts.ts';
import { type Db, randomId } from './db.ts';

/** 受け取り済みの印を残す長さ。端末の最後の送信分は、これを過ぎても消さない */
const OPS_KEEP_MS = 400 * 24 * 60 * 60 * 1000;
const HISTORY_ROWS = 100;

interface GroupRec {
  id: string;
  service: string;
  owner: string;
  scope: Scope;
  stamp: number;
  seq: number;
  device: string;
}
interface ItemRec {
  group_id: string;
  id: string;
  data: string | null;
  deleted: number;
  ver: string;
  stamp: number;
  rev: number;
  seq: number;
  device: string;
  person: string;
  fam: number;
  recovered: number;
}
interface VersionRec {
  n: number;
  group_id: string;
  id: string;
  data: string;
  ver: string;
  stamp: number;
  rev: number;
  device: string;
  person: string;
  fam: number;
  lost: number;
  kept_at: number;
}
interface Token {
  boot: string;
  /** ここまで受け取った */
  seq: number;
  /** この印を渡したときの、サーバー全体の最後の番号。巻き戻りに気づくのに使う */
  high: number;
  /** 端末が何も持たずに受け取り始めたときの番号。これより前に消えた件は、知らせなくてよい */
  floor: number;
  device: string;
}

const canSee = (g: GroupRec, person: string): boolean => g.owner === person || g.scope === 'family';

const isStamp = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
const isTime = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);

/** 中身を JSON 文字列にする。預かれないものは null */
function encode(data: unknown): string | null {
  const r = encodeData(data);
  return 'json' in r ? r.json : null;
}

function isValidOp(op: Op): boolean {
  if (!isGroupId(op.group) || !isTime(op.at)) return false;
  if (op.kind === 'group') return isService(op.service) && isScope(op.scope);
  if (!isStamp(op.base)) return false;
  if (op.kind === 'share') return isScope(op.scope);
  if (!isItemId(op.id) || (op.baseVer !== null && !isItemId(op.baseVer))) return false;
  return op.kind === 'delete' || (op.kind === 'put' && isScope(op.scope));
}

/** データの部屋。1件ずつ預かり、変わった分だけ配る */
export class Room {
  readonly #db: Db;
  readonly #now: () => number;
  readonly #boot = randomId(9);

  constructor(db: Db, now: () => number) {
    this.#db = db;
    this.#now = now;
    // 起動のたびに新しい世代にする。番号は時刻から始めるので、控えから戻す前に配った番号とは重ならない
    db.tx(() => {
      const last = this.#seq();
      const from = Math.max(last + 1, Math.trunc(now()) * 1000);
      db.run('UPDATE boots SET to_seq = ? WHERE to_seq IS NULL', last);
      db.run('INSERT INTO boots VALUES (?, ?, NULL)', this.#boot, from);
      db.run("UPDATE meta SET value = ? WHERE key = 'seq'", from);
    });
    this.sweep();
  }

  // ---- 番号と世代 ----

  #seq(): number {
    return this.#db.get<{ value: number }>("SELECT value FROM meta WHERE key = 'seq'")!.value;
  }
  #next(): number {
    return this.#db.get<{ value: number }>("UPDATE meta SET value = value + 1 WHERE key = 'seq' RETURNING value")!.value;
  }
  #token(seq: number, floor: number, device: string): string {
    return [this.#boot, seq, this.#seq(), floor, device].join(':');
  }
  #parseToken(raw: string): Token | null {
    const m = /^([\w-]{1,40}):(\d{1,16}):(\d{1,16}):(\d{1,16}):([\w-]{1,40})$/.exec(raw);
    if (!m) return null;
    return { boot: m[1]!, seq: Number(m[2]), high: Number(m[3]), floor: Number(m[4]), device: m[5]! };
  }
  /** 印を渡したあとの変更が、このサーバーから失われていないか */
  #isIntact(t: Token): boolean {
    const boot = this.#db.get<{ to_seq: number | null }>('SELECT to_seq FROM boots WHERE id = ?', t.boot);
    return boot !== undefined && t.seq <= t.high && t.high <= (boot.to_seq ?? this.#seq());
  }
  /** この番号の変更を、このサーバーが受け取ったことがあるか（控えから戻して失った分なら false） */
  #knows(rev: number): boolean {
    return this.#db.get('SELECT 1 FROM boots WHERE from_seq <= ?1 AND ?1 <= coalesce(to_seq, ?2)', rev, this.#seq()) !== undefined;
  }

  // ---- 読み書きの部品 ----

  #group(id: string): GroupRec | undefined {
    return this.#db.get<GroupRec>('SELECT * FROM groups WHERE id = ?', id);
  }
  #item(group: string, id: string): ItemRec | undefined {
    return this.#db.get<ItemRec>('SELECT * FROM items WHERE group_id = ? AND id = ?', group, id);
  }
  #hasVersion(group: string, id: string, ver: string): boolean {
    return this.#db.get('SELECT 1 FROM versions WHERE group_id = ? AND id = ? AND ver = ?', group, id, ver) !== undefined;
  }
  #save(i: ItemRec): void {
    this.#db.run(
      'INSERT OR REPLACE INTO items VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
      i.group_id, i.id, i.data, i.deleted, i.ver, i.stamp, i.rev, i.seq, i.device, i.person, i.fam, i.recovered,
    );
  }
  #keep(i: ItemRec, how: { lost?: boolean; trash?: boolean }): void {
    if (i.data === null) return;
    this.#db.run(
      `INSERT INTO versions (group_id, id, data, ver, stamp, rev, device, person, fam, lost, trash, kept_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      i.group_id, i.id, i.data, i.ver, i.stamp, i.rev, i.device, i.person, i.fam,
      how.lost ? 1 : 0, how.trash ? 1 : 0, this.#now(),
    );
  }
  /** 負けた版を履歴に入れる。件の番号も進めて、「この負けをまだ知らない端末」を見分けられるようにする */
  #keepLoser(cur: ItemRec, loser: Omit<ItemRec, 'rev' | 'seq'>): void {
    const n = this.#next();
    this.#keep({ ...loser, rev: n, seq: n }, { lost: true });
    this.#save({ ...cur, rev: n, seq: n });
  }

  #groupRow(g: GroupRec): GroupRow {
    return { t: 'group', group: g.id, service: g.service, owner: g.owner, scope: g.scope, stamp: g.stamp, seq: g.seq };
  }
  #itemRow(i: ItemRec): ItemRow {
    return {
      t: 'item', group: i.group_id, id: i.id, deleted: i.deleted === 1,
      data: i.data === null ? null : JSON.parse(i.data), ver: i.ver, stamp: i.stamp, rev: i.rev, seq: i.seq,
    };
  }

  #createGroup(id: string, service: string, scope: Scope, stamp: number, device: string): GroupRec {
    const g: GroupRec = { id, service, owner: ownerOf(id), scope, stamp, seq: this.#next(), device };
    this.#db.run('INSERT INTO groups VALUES (?, ?, ?, ?, ?, ?, ?)', g.id, g.service, g.owner, g.scope, g.stamp, g.seq, g.device);
    return g;
  }

  /**
   * 共有を切り替える。見えるかどうかはまとまりの1行で決まるので、一部だけ見える瞬間はない。
   * 「家族」にしたときは、まとまり→中の件の順に番号を振り直し、家族の端末が次の同期で全部受け取るようにする。
   * 「自分だけ」の間に消した件や前の版は fam が 0 のままなので、家族には渡らない。
   */
  #setScope(g: GroupRec, scope: Scope, stamp: number, device: string): void {
    const seq = scope === g.scope ? g.seq : this.#next();
    this.#db.run('UPDATE groups SET scope = ?, stamp = ?, seq = ?, device = ? WHERE id = ?', scope, stamp, seq, device, g.id);
    if (scope === g.scope || scope === 'private') return;
    const live = this.#db.all<{ id: string }>('SELECT id FROM items WHERE group_id = ? AND deleted = 0 ORDER BY seq', g.id);
    for (const { id } of live) {
      this.#db.run('UPDATE items SET seq = ?, fam = 1 WHERE group_id = ? AND id = ?', this.#next(), g.id, id);
    }
  }

  // ---- 端末からの変更 ----

  #apply(op: Op, me: Caller, skew: number): OpStatus {
    if (!isValidOp(op)) return 'invalid';
    const now = this.#now();
    /** 端末の時計のずれを直した「書いた時刻」。未来にはならない */
    const wrote = Math.max(0, Math.min(now, Math.trunc(op.at + skew)));
    const g = this.#group(op.group);

    if (op.kind === 'group') {
      if (ownerOf(op.group) !== me.person) return 'not_found';
      if (!g) this.#createGroup(op.group, op.service, op.scope, wrote, me.device);
      return 'ok';
    }
    if (!g || !canSee(g, me.person)) return 'not_found';
    if (op.kind === 'share') return this.#share(g, op, me, wrote);
    if (op.kind === 'put') return this.#put(g, op, me, wrote);
    return this.#delete(g, op, me, wrote);
  }

  #share(g: GroupRec, op: ShareOp, me: Caller, wrote: number): OpStatus {
    if (g.owner !== me.person) return 'forbidden';
    const sawCurrent = g.seq <= op.base || g.device === me.device;
    if (sawCurrent || wrote > g.stamp) this.#setScope(g, op.scope, Math.max(wrote, g.stamp + 1), me.device);
    return 'ok';
  }

  #sawCurrent(cur: ItemRec, op: PutOp | DeleteOp, me: Caller): boolean {
    return cur.rev <= op.base || cur.ver === op.baseVer || cur.device === me.device;
  }

  #put(g: GroupRec, op: PutOp, me: Caller, wrote: number): OpStatus {
    const data = encode(op.data);
    if (data === null) return 'invalid';
    const cur = this.#item(g.id, op.id);
    // 控えから戻したあと、別の端末がこの版を先に送り直していた
    if (cur && (cur.ver === op.uid || this.#hasVersion(g.id, op.id, op.uid))) return 'ok';
    // 「自分だけ」のつもりで書いたものを、黙って家族に見せない
    if (op.scope === 'private' && g.scope === 'family') return 'scope_changed';

    const mine = {
      group_id: g.id, id: op.id, data, deleted: 0, ver: op.uid, stamp: wrote,
      device: me.device, person: me.person, fam: g.scope === 'family' ? 1 : 0, recovered: 0,
    };
    if (cur) {
      const saw = this.#sawCurrent(cur, op, me);
      // 消した件への書き込みは、消した時刻に関係なく残す
      if (!saw && !cur.deleted && wrote <= cur.stamp) {
        this.#keepLoser(cur, mine);
        return 'ok';
      }
      this.#keep(cur, { lost: !saw });
      mine.stamp = Math.max(wrote, cur.stamp + 1);
    }
    const n = this.#next();
    this.#save({ ...mine, rev: n, seq: n });
    return 'ok';
  }

  #delete(g: GroupRec, op: DeleteOp, me: Caller, wrote: number): OpStatus {
    const cur = this.#item(g.id, op.id);
    if (!cur || cur.deleted) return 'ok';
    if (!this.#sawCurrent(cur, op, me)) return 'ok'; // 知らない間に直されていた。消さずに残す
    const stamp = Math.max(wrote, cur.stamp + 1);
    // いまの版には負けたが、消した人がまだ見ていない直しがあれば、それを残す
    const rival = this.#db.get<VersionRec>(
      `SELECT * FROM versions WHERE group_id = ? AND id = ? AND lost = 1 AND rev > ? AND device <> ? AND kept_at > ?
         AND ver <> ? AND fam >= ? ORDER BY stamp DESC, n DESC LIMIT 1`,
      g.id, op.id, op.base, me.device, this.#now() - KEEP_MS, op.baseVer ?? '', g.scope === 'family' ? 1 : 0,
    );
    const n = this.#next();
    if (rival) {
      this.#db.run('DELETE FROM versions WHERE n = ?', rival.n);
      this.#keep(cur, {});
      this.#save({
        ...cur, data: rival.data, ver: rival.ver, device: rival.device, person: rival.person, fam: rival.fam,
        recovered: 0, stamp, rev: n, seq: n,
      });
      return 'ok';
    }
    this.#keep(cur, { trash: true });
    this.#save({
      ...cur, data: null, deleted: 1, ver: op.uid, device: me.device, person: me.person,
      fam: g.scope === 'family' ? 1 : 0, recovered: 0, stamp, rev: n, seq: n,
    });
    return 'ok';
  }

  #result(op: Op, status: OpStatus, me: Caller): OpResult {
    const out: OpResult = { uid: op.uid, status };
    if (status === 'invalid') return out;
    const g = this.#group(op.group);
    if (!g || !canSee(g, me.person)) return out;
    if (op.kind === 'group' || op.kind === 'share') {
      if (g.owner === me.person) out.group = this.#groupRow(g);
      return out;
    }
    const i = this.#item(g.id, op.id);
    if (i && this.#canSeeItem(g, i, me)) out.item = this.#itemRow(i);
    return out;
  }
  #canSeeItem(g: GroupRec, i: ItemRec, me: Caller): boolean {
    return g.owner === me.person || i.deleted === 0 || i.fam === 1;
  }

  sync(me: Caller, req: SyncRequest): SyncResponse {
    return this.#db.tx((): SyncResponse => {
      let from: Token | null = null;
      if (req.token !== null) {
        from = this.#parseToken(req.token);
        if (!from || !this.#isIntact(from)) return { status: 'rewound' };
        if (from.device !== me.device) return { status: 'resync', token: this.#token(0, this.#seq(), me.device) };
      }

      const results: OpResult[] = [];
      if (req.ops.length > 0) {
        const now = this.#now();
        const skew = now - req.now;
        const { batch } = this.#db.get<{ batch: number }>(
          'UPDATE devices SET batch = batch + 1 WHERE id = ? RETURNING batch', me.device,
        )!;
        for (const op of req.ops) {
          const done = this.#db.get<{ status: OpStatus }>('SELECT status FROM ops WHERE device = ? AND uid = ?', me.device, op.uid);
          let status: OpStatus;
          if (done) {
            status = done.status;
            this.#db.run('UPDATE ops SET batch = ? WHERE device = ? AND uid = ?', batch, me.device, op.uid);
          } else {
            status = this.#apply(op, me, skew);
            this.#db.run('INSERT INTO ops VALUES (?, ?, ?, ?, ?)', me.device, op.uid, batch, now, status);
          }
          results.push({ uid: op.uid, status });
        }
        // 全部入れ終えたあとの状態を返す
        req.ops.forEach((op, i) => (results[i] = this.#result(op, results[i]!.status, me)));
      }

      const seq = from?.seq ?? 0;
      const floor = from?.floor ?? this.#seq();
      const page = this.#page(me, seq, floor);
      return { status: 'ok', results, rows: page.rows, more: page.more, token: this.#token(page.seq, floor, me.device) };
    });
  }

  /** seq より後の変更を、番号の順に1ページ分 */
  #page(me: Caller, seq: number, floor: number): { rows: Row[]; seq: number; more: boolean } {
    const db = this.#db;
    if (seq === 0) db.run('DELETE FROM seen WHERE device = ?', me.device);
    else {
      // 「見えなくなった」が届いたことを、端末の印が進んだことで確認できた分
      db.run(
        `DELETE FROM seen WHERE device = ?1 AND group_id IN (
           SELECT g.id FROM seen s JOIN groups g ON g.id = s.group_id
           WHERE s.device = ?1 AND g.owner <> ?2 AND g.scope <> 'family' AND g.seq <= ?3)`,
        me.device, me.person, seq,
      );
    }
    const limit = LIMITS.pageRows + 1;
    const groups = db.all<GroupRec>(
      `SELECT g.* FROM groups g WHERE g.seq > ?1 AND (g.owner = ?2 OR g.scope = 'family'
         OR EXISTS (SELECT 1 FROM seen s WHERE s.device = ?3 AND s.group_id = g.id))
       ORDER BY g.seq LIMIT ?4`,
      seq, me.person, me.device, limit,
    );
    const found: { seq: number; row: () => Row; bytes: number }[] = groups.map((g) => ({
      seq: g.seq,
      bytes: 200,
      row: () => {
        if (!canSee(g, me.person)) return { t: 'gone', group: g.id, seq: g.seq };
        if (g.owner !== me.person && db.run('INSERT OR IGNORE INTO seen VALUES (?, ?)', me.device, g.id) > 0) {
          // 渡した記録も「控えから戻すと失われるもの」なので、番号を進めて巻き戻りに気づけるようにする
          this.#next();
        }
        return this.#groupRow(g);
      },
    }));
    // 中身は大きいので、入れると決まった分だけを読む
    const items = db.all<{ seq: number; group_id: string; id: string; bytes: number }>(
      `SELECT i.seq, i.group_id, i.id, coalesce(length(i.data), 0) AS bytes
       FROM items i JOIN groups g ON g.id = i.group_id
       WHERE i.seq > ?1 AND (g.owner = ?2 OR (g.scope = 'family' AND (i.deleted = 0 OR i.fam = 1)))
         AND (i.deleted = 0 OR i.seq > ?3)
       ORDER BY i.seq LIMIT ?4`,
      seq, me.person, floor, limit,
    );
    for (const i of items) {
      found.push({ seq: i.seq, bytes: i.bytes + 200, row: () => this.#itemRow(this.#item(i.group_id, i.id)!) });
    }
    found.sort((a, b) => a.seq - b.seq);

    const rows: Row[] = [];
    let bytes = 0;
    let last = seq;
    for (const f of found) {
      if (rows.length >= LIMITS.pageRows || (rows.length > 0 && bytes + f.bytes > LIMITS.pageBytes)) {
        return { rows, seq: last, more: true };
      }
      rows.push(f.row());
      bytes += f.bytes;
      last = f.seq;
    }
    return { rows, seq: this.#seq(), more: false };
  }

  // ---- 控えから戻したあとの送り直し ----

  /** 端末の印が本当に「失われた時点」を指しているときだけ受け付ける */
  recover(me: Caller, req: RecoverRequest): RecoverResponse | null {
    return this.#db.tx(() => {
      const from = this.#parseToken(req.token);
      if (from && this.#isIntact(from)) return null;
      const groups = req.groups.map((g) => this.#recoverGroup(g, me));
      const items = req.items.map((i) => this.#recoverItem(i, me));
      return { groups, items, token: this.#token(0, this.#seq(), me.device) };
    });
  }

  #recoverGroup(r: RecoverGroup, me: Caller): OpStatus {
    if (!isGroupId(r.group) || !isService(r.service) || !isScope(r.scope) || !isStamp(r.stamp) || !isStamp(r.rev)) return 'invalid';
    const owner = ownerOf(r.group);
    const stamp = Math.min(r.stamp, this.#now());
    const g = this.#group(r.group);
    if (owner !== me.person) {
      // 家族の端末は、失われたまとまりを「家族」として作り直せるだけ。いまある共有の状態は変えられない。
      // まとまりが「自分だけ」に変わっていても、作り直せたときと同じ返事をする
      if (!this.#db.get('SELECT 1 FROM people WHERE id = ?', owner)) return 'not_found';
      if (!g) this.#createGroup(r.group, r.service, 'family', stamp, me.device);
      return 'ok';
    }
    if (!g) this.#createGroup(r.group, r.service, r.scope, stamp, me.device);
    else if (!this.#knows(r.rev) && stamp > g.stamp) this.#setScope(g, r.scope, stamp, me.device);
    return 'ok';
  }

  #recoverItem(r: RecoverItem, me: Caller): OpStatus {
    if (!isGroupId(r.group) || !isItemId(r.id) || !isItemId(r.ver) || !isStamp(r.stamp) || !isStamp(r.rev) || !isScope(r.scope)) return 'invalid';
    const data = r.deleted ? null : encode(r.data);
    if (!r.deleted && data === null) return 'invalid';
    const g = this.#group(r.group);
    if (!g) return 'not_found';
    const visible = canSee(g, me.person);
    const mine = g.owner === me.person;
    const cur = this.#item(r.group, r.id);
    if (cur && (cur.ver === r.ver || this.#knows(r.rev) || this.#hasVersion(r.group, r.id, r.ver))) return 'ok';

    const next = {
      group_id: r.group, id: r.id, data, deleted: r.deleted ? 1 : 0, ver: r.ver, stamp: Math.min(r.stamp, this.#now()),
      device: me.device, person: me.person, fam: g.scope === 'family' || !mine ? 1 : 0, recovered: 1,
    };
    if (r.deleted) {
      if (!visible || (!cur && !mine)) return 'ok';
      // 家族が知らない件の「消した」は、家族には渡さない
      if (!cur || cur.deleted) next.fam = cur?.fam ?? 0;
      // 戻したあとに直された件は、消さずに残す
      if (cur && !cur.deleted && ((cur.rev > r.rev && !cur.recovered) || cur.stamp >= next.stamp)) return 'ok';
      if (cur?.deleted) return 'ok';
    } else {
      if (mine && r.scope === 'private' && g.scope === 'family') return 'scope_changed';
      if (cur) {
        // 見えないまとまりには、いまの版を動かさず、持ち主の履歴に入れるだけにする
        const reviveUnseen = cur.deleted === 1 && !cur.recovered && cur.rev > r.rev;
        if (!visible || (!reviveUnseen && next.stamp <= cur.stamp)) {
          this.#keepLoser(cur, next);
          return 'ok';
        }
        next.stamp = Math.max(next.stamp, cur.stamp + 1);
      }
    }
    if (cur) this.#keep(cur, { trash: r.deleted });
    const n = this.#next();
    this.#save({ ...next, rev: n, seq: n });
    return 'ok';
  }

  // ---- 履歴とゴミ箱（戻すのは、端末からのふつうの書き込み） ----

  /** 見えない、存在しない、どちらでも空を返す */
  history(me: Caller, group: string, id: string, before: number | null): HistoryResponse {
    const g = this.#group(group);
    if (!g || !canSee(g, me.person)) return { versions: [], next: null };
    const rows = this.#db.all<VersionRec>(
      `SELECT * FROM versions WHERE group_id = ? AND id = ? AND fam >= ? AND kept_at > ? AND n < ? ORDER BY n DESC LIMIT ?`,
      group, id, g.owner === me.person ? 0 : 1, this.#now() - KEEP_MS, before ?? Number.MAX_SAFE_INTEGER, HISTORY_ROWS,
    );
    const { page, next } = this.#cut(rows);
    return { versions: page.map((v) => this.#versionRow(v, g.scope)), next };
  }

  trash(me: Caller, before: number | null): TrashResponse {
    const rows = this.#db.all<VersionRec & { service: string; scope: Scope }>(
      `SELECT v.*, g.service, g.scope FROM versions v
       JOIN items i ON i.group_id = v.group_id AND i.id = v.id
       JOIN groups g ON g.id = v.group_id
       WHERE v.trash = 1 AND i.deleted = 1 AND v.kept_at > ?1 AND v.n < ?2
         AND (g.owner = ?3 OR (g.scope = 'family' AND i.fam = 1 AND v.fam = 1))
         AND v.n = (SELECT max(n) FROM versions w WHERE w.group_id = v.group_id AND w.id = v.id AND w.trash = 1)
       ORDER BY v.n DESC LIMIT ?4`,
      this.#now() - KEEP_MS, before ?? Number.MAX_SAFE_INTEGER, me.person, HISTORY_ROWS,
    );
    const { page, next } = this.#cut(rows);
    return {
      items: page.map((v) => ({ ...this.#versionRow(v, v.scope), service: v.service, deletedAt: v.kept_at })),
      next,
    };
  }
  #versionRow(v: VersionRec, scope: Scope): VersionRow {
    return {
      group: v.group_id, id: v.id, ver: v.ver, data: JSON.parse(v.data) as unknown, stamp: v.stamp, rev: v.rev,
      person: v.person, lost: v.lost === 1, ownerOnly: scope === 'family' && v.fam === 0,
    };
  }
  #cut<T extends VersionRec>(rows: T[]): { page: T[]; next: number | null } {
    let bytes = 0;
    let count = 0;
    for (const r of rows) {
      bytes += r.data.length;
      if (count > 0 && bytes > LIMITS.pageBytes) break;
      count++;
    }
    const page = rows.slice(0, count);
    const more = count < rows.length || rows.length === HISTORY_ROWS;
    return { page, next: more ? page.at(-1)!.n : null };
  }

  // ---- 掃除 ----

  /** 30日を過ぎた中身を消す */
  sweep(): void {
    const now = this.#now();
    this.#db.tx(() => {
      this.#db.run('DELETE FROM versions WHERE kept_at <= ?', now - KEEP_MS);
      this.#db.run('DELETE FROM codes WHERE expires_at <= ?', now);
      this.#db.run(
        'DELETE FROM ops WHERE at <= ? AND batch < (SELECT batch FROM devices d WHERE d.id = ops.device)',
        now - OPS_KEEP_MS,
      );
    });
  }
}

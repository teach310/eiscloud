import assert from 'node:assert/strict';
import { DAY, type Device, type Fault, MIN, World, random } from './harness.ts';
import type { Scope } from '../src/client/index.ts';

const SERVICES = ['notes', 'things'] as const;
const TOKEN = /tok\d+x/g;
const ITEM = /itm\d+x/g;
const GROUP = /[0-9a-f]{24}\.[0-9a-f]{32}/g;

/**
 * 「家族に見えてよいもの」を、本体の仕組み（fam の印など）とは別に数えるための仕掛け。
 * まとまりが「家族」の間に、いまの版としてあったものだけを記録する。
 */
const WATCH = `
CREATE TABLE exposed (v TEXT PRIMARY KEY);
CREATE TABLE opened (v TEXT PRIMARY KEY); -- 「家族」のまとまりに直接入った中身
CREATE TRIGGER watch_put AFTER INSERT ON items WHEN new.deleted = 0 AND (SELECT scope FROM groups WHERE id = new.group_id) = 'family'
BEGIN
  INSERT OR IGNORE INTO opened SELECT new.data WHERE new.data NOT IN (SELECT v FROM exposed);
  INSERT OR IGNORE INTO exposed VALUES (new.data), (new.id), (new.group_id);
END;
CREATE TRIGGER watch_share AFTER UPDATE OF scope ON groups WHEN new.scope = 'family'
BEGIN
  INSERT OR IGNORE INTO exposed VALUES (new.id);
  INSERT OR IGNORE INTO exposed SELECT data FROM items WHERE group_id = new.id AND deleted = 0;
  INSERT OR IGNORE INTO exposed SELECT id FROM items WHERE group_id = new.id AND deleted = 0;
END;
CREATE TRIGGER watch_group AFTER INSERT ON groups WHEN new.scope = 'family'
BEGIN INSERT OR IGNORE INTO exposed VALUES (new.id); END;`;

export interface SimOptions {
  steps: number;
  /** 何日も時間を飛ばす。30日で消えるものが出るので、「書いたものが全部どこかにある」は見ない */
  longGaps?: boolean;
  /** 途中で、サーバーを控えの時点に戻す */
  rewind?: boolean;
}

/** ランダムな操作、順番、切断、時計のずれ、サーバーの再起動。最後に全部つないで、あるべき姿かを見る */
export async function simulate(seed: number, opts: SimOptions): Promise<void> {
  const r = random(seed);
  const w = new World();
  w.app.db.raw.exec(WATCH);
  const people = [w.person('one'), w.person('two')];
  const devices: Device[] = [];
  for (const p of people) for (let i = 0; i < 2; i++) devices.push(await w.device(p, { mergeMs: 0 }));
  for (const d of devices) {
    d.skew = r.pick([0, 0, 3 * MIN, -DAY, 400 * DAY]);
    d.fault = () => r.pick<Fault>(['none', 'none', 'none', 'drop_request', 'drop_reply']);
  }

  const groups: string[] = [];
  const written = new Map<string, { by: string; scope: Scope }>();
  const allowed = new Set<string>();
  let n = 0;
  const owner = (g: string): string => g.split('.')[0]!;

  const collectAllowed = (): void => {
    // 「自分だけ」のつもりで書いたものが、本人が共有を切り替えたのでもないのに「家族」に入っていないか
    for (const { v } of w.app.db.all<{ v: string }>('SELECT v FROM opened')) {
      const t = v.replaceAll('"', '');
      assert.ok(allowed.has(t) || written.get(t)!.scope === 'family', `${t} が、黙って家族に入った`);
    }
    w.app.db.run('DELETE FROM opened');
    for (const { v } of w.app.db.all<{ v: string }>('SELECT v FROM exposed')) allowed.add(v.replaceAll('"', ''));
  };
  /** 新しく返した分に、相手に見えてはいけないものがないか */
  const checkReplies = (): void => {
    collectAllowed();
    for (const { person, path, text } of w.replies.splice(0)) {
      for (const t of text.match(TOKEN) ?? []) {
        const src = written.get(t)!;
        const ok = src.by === person || allowed.has(t) || src.scope === 'family' || ownsToken(person, t);
        assert.ok(ok, `${path}: ${t} が漏れた`);
      }
      for (const i of text.match(ITEM) ?? []) {
        assert.ok(allowed.has(i) || owner(itemGroup.get(i)!) === person || itemBy.get(i) === person, `${path}: ${i} が漏れた`);
      }
      for (const g of text.match(GROUP) ?? []) assert.ok(owner(g) === person || allowed.has(g), `${path}: まとまりの ID が漏れた`);
    }
  };
  const itemGroup = new Map<string, string>();
  const itemBy = new Map<string, string>();
  const newItem = (d: Device, g: string): string => {
    const id = `itm${n++}x`;
    itemGroup.set(id, g);
    itemBy.set(id, d.person);
    return id;
  };
  const tokenGroups = new Map<string, Set<string>>();
  const ownsToken = (person: string, t: string): boolean => [...(tokenGroups.get(t) ?? [])].some((g) => owner(g) === person);
  const token = (d: Device, g: string, scope: Scope): string => {
    const t = `tok${n++}x`;
    written.set(t, { by: d.person, scope });
    tokenGroups.set(t, new Set([g]));
    return t;
  };

  const act = async (d: Device): Promise<void> => {
    w.now += r.int(5 * MIN);
    const views = (await Promise.all(SERVICES.map((s) => d.cloud.groups(s)))).flat();
    const items = (await Promise.all(SERVICES.map((s) => d.cloud.items(s)))).flat();
    const g = views.length > 0 ? r.pick(views) : null;
    const roll = r.int(100);
    if (!g || roll < 6) {
      groups.push(await d.create(r.pick(SERVICES), r.pick(['private', 'family'])));
    } else if (roll < 24) {
      await d.put(g.group, newItem(d, g.group), token(d, g.group, g.scope));
    } else if (roll < 48 && items.length > 0) {
      const i = r.pick(items);
      await d.put(i.group, i.id, token(d, i.group, i.scope));
    } else if (roll < 58 && items.length > 0) {
      const i = r.pick(items);
      await d.remove(i.group, i.id);
    } else if (roll < 66 && g.mine) {
      await d.share(g.group, g.scope === 'family' ? 'private' : 'family');
    } else if (roll < 70) {
      await d.reopen();
    } else if (roll < 74 && groups.length > 0) {
      // 見えないはずのまとまりの履歴も、わざと尋ねる
      const ids = [...itemGroup.keys()];
      const id = ids.length > 0 ? r.pick(ids) : 'itm0x';
      await d.cloud.history(itemGroup.get(id) ?? r.pick(groups), id).catch(() => undefined);
    } else if (roll < 78) {
      const trash = await d.cloud.trash().catch(() => null);
      const v = trash?.items[0];
      const at = v && views.find((x) => x.group === v.group);
      if (v && at && r.chance(0.5)) await d.cloud.write((x) => x.put(v.group, v.id, token(d, v.group, at.scope)));
    } else if (roll < 82) {
      const h = (await d.cloud.held())[0];
      if (h && h.reason === 'scope_changed' && r.chance(0.6)) {
        const at = views.find((x) => x.group === h.group);
        if (at) {
          await d.cloud.resendHeld(h.k, at.scope);
          written.set(String(h.data), { by: d.person, scope: at.scope });
        }
      } else if (h && h.reason === 'not_found') {
        const fresh = await d.cloud.saveHeldAsNew(h.k);
        groups.push(fresh);
        tokenGroups.get(String(h.data))!.add(fresh);
        written.set(String(h.data), { by: d.person, scope: 'private' });
      }
    } else if (opts.longGaps && roll < 84) {
      w.now += r.int(45) * DAY;
      w.app.room.sweep();
    } else {
      await d.cloud.sync();
    }
  };
  const run = async (steps: number): Promise<void> => {
    // 端末ごとにしばらく続けて動かし、オフラインの期間を作る
    for (let i = 0; i < steps; ) {
      const d = r.pick(devices);
      d.offline = r.chance(0.5);
      for (let k = r.int(8); k >= 0 && i < steps; k--, i++) {
        await act(d);
        checkReplies();
      }
      d.offline = false;
    }
  };
  const settle = async (): Promise<void> => {
    for (const d of devices) d.fault = () => 'none';
    for (let i = 0; i < 3; i++) for (const d of devices) await d.sync();
    checkReplies();
  };
  const locals = async (): Promise<string[]> => {
    const out: string[] = [];
    for (const d of devices) {
      out.push(...Object.values(await d.view()).map(String), ...(await d.cloud.held()).map((h) => String(h.data)));
    }
    return out;
  };

  try {
    let mustKeep: string[] = [];
    if (opts.rewind) {
      await run(Math.floor(opts.steps / 3));
      const saved = w.backup();
      await run(Math.floor(opts.steps / 3));
      if (r.chance(0.5)) await settle();
      collectAllowed();
      mustKeep = await locals();
      w.restore(saved);
      for (const d of devices) d.fault = () => r.pick<Fault>(['none', 'none', 'drop_request', 'drop_reply']);
      await run(Math.floor(opts.steps / 3));
    } else {
      await run(opts.steps);
    }
    await settle();
    await assertSettled(w, devices, opts, written, mustKeep);
  } catch (e) {
    throw new Error(`種 ${seed} で失敗（再現: npm run test:long -- --seed ${seed}${opts.longGaps ? ' --gaps' : ''}${opts.rewind ? ' --rewind' : ''} --steps ${opts.steps}）`, { cause: e });
  } finally {
    w.end();
  }
}

async function assertSettled(
  w: World, devices: Device[], opts: SimOptions, written: Map<string, unknown>, mustKeep: string[],
): Promise<void> {
  const rows = w.app.db.all<{ g: string; id: string; data: string; scope: string; owner: string }>(
    `SELECT i.group_id AS g, i.id, i.data, g.scope, g.owner FROM items i JOIN groups g ON g.id = i.group_id WHERE i.deleted = 0`,
  );
  const allGroups = w.app.db.all<{ id: string; scope: string; owner: string }>('SELECT id, scope, owner FROM groups ORDER BY id');
  for (const d of devices) {
    assert.equal(await d.cloud.pendingCount(), 0);
    assert.deepEqual(await d.groups(), allGroups.filter((g) => g.scope === 'family' || g.owner === d.person).map((g) => g.id));
    const want = rows.filter((x) => x.scope === 'family' || x.owner === d.person);
    assert.deepEqual(
      await d.view(),
      Object.fromEntries(want.map((x) => [`${x.g}/${x.id}`, JSON.parse(x.data)] as const).sort(([a], [b]) => (a < b ? -1 : 1))),
    );
  }

  const stored = [...rows.map((x) => x.data), ...w.app.db.all<{ data: string }>('SELECT data FROM versions').map((v) => v.data)]
    .map((s) => String(JSON.parse(s)));
  assert.equal(new Set(stored).size, stored.length, '同じ書き込みが二重に入っている');
  if (opts.longGaps) return;
  const held = (await Promise.all(devices.map((d) => d.cloud.held()))).flat().map((h) => String(h.data));
  const somewhere = new Set([...stored, ...held]);
  // 書いたものは、いまの版、履歴、「送れなかった分」のどれかに必ずある。
  // 控えから戻したときは、その時点で端末の画面にあったものについて見る（履歴はサーバーにしかない）
  for (const t of opts.rewind ? mustKeep : written.keys()) assert.ok(somewhere.has(t), `${t} が消えた`);
}

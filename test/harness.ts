import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { App } from '../src/server/app.ts';
import { type RandomBytes, secureRandom } from '../src/server/db.ts';
import { Cloud, type CloudOptions } from '../src/client/index.ts';
import { MemoryStore, type Store } from '../src/client/store.ts';

export const MIN = 60_000;
export const DAY = 24 * 60 * MIN;

export type Fault = 'none' | 'drop_request' | 'drop_reply';

/** HTTP の代わりに、同じ窓口を直接呼ぶサーバー。控えと復元、通信の失敗を試せる */
export class World {
  readonly dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
  now = Date.UTC(2030, 0, 1);
  app: App;
  /** 人ごとの、サーバーからの返事の生の文字列 */
  readonly replies: { person: string; path: string; text: string }[] = [];
  #files = 0;

  readonly random: RandomBytes;

  /** random を渡すと、ID も鍵もそこから作る */
  constructor(random: RandomBytes = secureRandom) {
    this.random = random;
    this.app = this.#open(':memory:');
  }
  #open(path: string): App {
    return new App(path, () => this.now, this.random);
  }
  file(): string {
    return join(this.dir, `${this.#files++}.db`);
  }
  person(name: string, admin = false): string {
    return this.app.accounts.addPerson(name, admin).id;
  }
  call(path: string, key: string | null, body: unknown): { status: number; body: unknown } {
    this.now += 7; // 同じ時刻に何でも起きることがないように、少しずつ進める
    const sent: unknown = JSON.parse(JSON.stringify(body));
    const me = this.app.caller(key ? `Bearer ${key}` : undefined);
    const reply =
      path === '/v1/register' ? this.app.register(sent)
      : me ? this.app.handle(path, me, sent)
      : { status: 401, body: { error: 'unauthorized' } };
    const text = JSON.stringify(reply.body);
    if (me) this.replies.push({ person: me.person, path, text });
    return { status: reply.status, body: JSON.parse(text) };
  }
  backup(): string {
    const to = this.file();
    this.app.db.raw.exec(`VACUUM INTO '${to}'`);
    return to;
  }
  restore(from: string): void {
    this.app.close();
    this.app = this.#open(from);
  }
  async device(person: string, options: CloudOptions = {}): Promise<Device> {
    const d = new Device(this, person, options);
    await d.reopen();
    await d.register();
    return d;
  }
  end(): void {
    this.app.close();
    rmSync(this.dir, { recursive: true, force: true });
  }
}

export class Device {
  readonly world: World;
  readonly person: string;
  readonly #options: CloudOptions;
  readonly store: Store;
  cloud!: Cloud;
  /** 端末の時計のずれ */
  skew = 0;
  offline = false;
  /** この端末の鍵。ライブラリを通さない問い合わせを試すのに使う */
  key = '';
  fault: () => Fault = () => 'none';
  /** サーバーに届く直前に呼ぶ。返した関数は、サーバーが処理した直後に呼ぶ */
  onArrive: ((path: string, body: unknown) => Promise<(reply: unknown) => void>) | null = null;
  /** 返事が届いてから、ライブラリが処理するまでの間に割り込む */
  afterReply: (() => Promise<void>) | null = null;

  constructor(world: World, person: string, options: CloudOptions) {
    this.world = world;
    this.person = person;
    this.#options = options;
    this.store = options.store ?? new MemoryStore();
  }
  /** アプリを開き直す。端末に残したものだけが引き継がれる */
  async reopen(): Promise<void> {
    this.cloud = await Cloud.open({
      store: this.store,
      mergeMs: 0,
      now: () => this.world.now + this.skew,
      newId: () => this.world.random(16).toString('hex'),
      transport: async (path, key, body) => {
        const fault = this.offline ? 'drop_request' : this.fault();
        if (fault === 'drop_request') throw new Error('offline');
        if (key) this.key = key;
        const arrived = await this.onArrive?.(path, body);
        const reply = this.world.call(path, key, body);
        arrived?.(reply.body);
        if (fault === 'drop_reply') throw new Error('offline');
        await this.afterReply?.();
        return reply;
      },
      ...this.#options,
    });
  }
  async register(): Promise<void> {
    await this.cloud.register(this.world.app.accounts.issueCode(this.person)!.code, 'test');
  }
  put(group: string, id: string, data: unknown): Promise<void> {
    this.world.now += 11;
    return this.cloud.write((w) => w.put(group, id, data));
  }
  remove(group: string, id: string): Promise<void> {
    this.world.now += 11;
    return this.cloud.write((w) => w.remove(group, id));
  }
  share(group: string, scope: 'private' | 'family'): Promise<void> {
    this.world.now += 11;
    return this.cloud.write((w) => w.share(group, scope));
  }
  create(service: string, scope: 'private' | 'family'): Promise<string> {
    return this.cloud.write((w) => w.createGroup(service, scope));
  }
  async sync(): Promise<void> {
    const outcome = await this.cloud.sync();
    if (outcome !== 'ok') throw new Error(`sync: ${outcome}`);
  }
  /** 見えているまとまりの ID */
  async groups(): Promise<string[]> {
    return [...(await this.cloud.groups('notes')), ...(await this.cloud.groups('things'))].map((g) => g.group).sort();
  }
  /** 見えている件を { "まとまり/件": 中身 } にする */
  async view(...services: string[]): Promise<Record<string, unknown>> {
    const out: Record<string, unknown> = {};
    for (const s of services.length > 0 ? services : ['notes', 'things']) {
      for (const i of await this.cloud.items(s)) out[`${i.group}/${i.id}`] = i.data;
    }
    return Object.fromEntries(Object.entries(out).sort(([a], [b]) => (a < b ? -1 : 1)));
  }
}

/** 種から決まる乱数。失敗したときに同じ順番を再現できる */
export function random(seed: number) {
  let a = seed >>> 0;
  const next = (): number => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  return {
    chance: (p: number): boolean => next() < p,
    int: (n: number): number => Math.floor(next() * n),
    bytes: (size: number): Buffer => Buffer.from(Array.from({ length: size }, () => Math.floor(next() * 256))),
    pick: <T>(list: readonly T[]): T => list[Math.floor(next() * list.length)]!,
  };
}
export type Random = ReturnType<typeof random>;

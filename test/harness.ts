import { copyFileSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Cloud, type CloudOptions } from '../src/client/index.ts';
import { MemoryStore, type Store } from '../src/client/store.ts';
import type { FileTransport } from '../src/client/index.ts';
import { type Client, RustCloud, RustStore } from './rust-client.ts';
import { type Outside, PART, Server, secureRandom } from './testkit.ts';

export const MIN = 60_000;
export const DAY = 24 * 60 * MIN;

/** 端末に、どちらの版を使うか。ts は src/client/、rust は client/、mix は端末ごとに混ぜる */
export type Engine = 'ts' | 'rust' | 'mix';
/** 試験で使う版。環境変数 EISCLOUD_CLIENT で変える */
export const testing: { client: Engine } = { client: (process.env['EISCLOUD_CLIENT'] ?? 'ts') as Engine };
/** 乱数試験の回数。Rust 版では、同じことの繰り返しなので減らす（たくさん回すのは npm run test:long） */
export const rounds = (n: number): number => (testing.client === 'ts' ? n : Math.ceil(n / 10));

export type Fault = 'none' | 'drop_request' | 'drop_reply';

/** 端末の置き場に上限がある端末 */
class SmallStore extends MemoryStore {
  constructor(limit: number) {
    super();
    const { put, get, keys } = this.bodies;
    this.bodies.put = async (k, body) => {
      let total = body.size;
      for (const key of await keys()) if (key !== k) total += (await get(key))?.size ?? 0;
      if (total > limit) throw new DOMException('full', 'QuotaExceededError');
      return put(k, body);
    };
  }
}

/** HTTP の代わりに、同じ窓口を直接呼ぶサーバー。控えと復元、通信の失敗を試せる */
export class World implements Outside {
  readonly dir = mkdtempSync(join(tmpdir(), 'eiscloud-'));
  now = Date.UTC(2030, 0, 1);
  app: Server;
  readonly random: Random | null;
  /** ディスクの空き */
  free?: number;
  limits: { limit?: number; minFree?: number } = {};
  /** ファイルの置き場所。なければ dir の中の files */
  filesDir: string | null = null;
  /** 人ごとの、サーバーからの返事の生の文字列 */
  readonly replies: { person: string; path: string; text: string }[] = [];
  /** サーバーの中の失敗（500）。通信の失敗として見えなくならないように、最後にまとめて見る */
  readonly failures: string[] = [];
  readonly #people = new Map<string, string>();
  #files = 0;
  readonly #stores: Store[] = [];
  /** 端末の、手元の記録の置き場所。これで、どちらの版を使うかが決まる。limit は、置けるファイルの、全部の大きさ */
  store(limit: number | null = null): Store {
    const { client } = testing;
    const rust = client === 'rust' || (client === 'mix' && (this.random ? this.random.chance(0.5) : this.#stores.length % 2 === 0));
    const store = rust ? new RustStore({ limit }) : limit === null ? new MemoryStore() : new SmallStore(limit);
    this.#stores.push(store);
    return store;
  }

  /** random を渡すと、ID も鍵もそこから作る */
  constructor(given: Random | null = null) {
    this.random = given;
    this.app = this.#open(':memory:');
  }
  /** いま開いているデータベース。メモリの中なら '' */
  path = '';
  /** いま使っている、ファイルの置き場所 */
  get files(): string {
    return this.filesDir ?? join(this.dir, 'files');
  }
  #open(path: string): Server {
    this.path = path === ':memory:' ? '' : path;
    return new Server(path, this, { files: this.files, ...this.limits });
  }
  bytes(size: number): Buffer {
    return this.random ? this.random.bytes(size) : secureRandom(size);
  }
  file(): string {
    return join(this.dir, `${this.#files++}.db`);
  }
  person(name: string, admin = false): string {
    return this.app.accounts.addPerson(name, admin).id;
  }
  call(path: string, key: string | null, body: unknown): { status: number; body: unknown; server?: string } {
    this.now += 7; // 同じ時刻に何でも起きることがないように、少しずつ進める
    const { status, text } = this.app.call(path, key ? `Bearer ${key}` : null, Buffer.from(JSON.stringify(body)));
    const reply: unknown = JSON.parse(text);
    if (status === 500) this.failures.push(path);
    if (path === '/v1/register' && status === 200) {
      const { key, person } = reply as { key: string; person: string };
      this.#people.set(key, person);
    } else if (status !== 401) this.replies.push({ person: this.#people.get(key!)!, path, text });
    return { status, body: reply, ...(status === 401 && { server: this.app.id }) };
  }
  part(key: string, info: { group: string; id: string; n: number; hash: string }, body: Buffer): { status: number; body: unknown } {
    const { status, text } = this.app.part(`Bearer ${key}`, info, body);
    if (status === 1) this.failures.push('part');
    if (status !== 401) this.replies.push({ person: this.#people.get(key)!, path: '/v1/files/part', text });
    return { status: status === 1 ? 500 : status, body: status === 1 ? {} : JSON.parse(text) };
  }
  /** 受け取れたファイルを、そのたびに見る */
  onFile: ((person: string, id: string, bytes: Buffer) => void) | null = null;
  getFile(key: string, file: { group: string; id: string; hash: string }): { status: number; bytes: Buffer | null } {
    const { status, text } = this.app.file(`Bearer ${key}`, file);
    if (status === 1) this.failures.push('get');
    if (status !== 200) return { status: status === 1 ? 500 : status, bytes: null };
    const bytes = Buffer.from(text, 'hex');
    this.onFile?.(this.#people.get(key)!, file.id, bytes);
    return { status, bytes };
  }
  backup(): string {
    const to = this.file();
    this.app.db.exec(`VACUUM INTO '${to}'`);
    return to;
  }
  /** restore が写したもののうち、いま使っているもの */
  #copy = '';
  /** 写してから開く。そのまま開くと、動いている間に控えが書き換わり、同じ控えにもう一度戻せない */
  restore(from: string): void {
    this.app.close();
    const [old, to] = [this.#copy, this.file()];
    copyFileSync(from, to);
    // 大きなデータベースに何度も戻す試験で、置き場をいっぱいにしない
    if (old) for (const end of ['', '-wal', '-shm']) rmSync(old + end, { force: true });
    this.#copy = to;
    this.app = this.#open(to);
    // 戻すコマンド（server の room::restored）と同じく、ほかのサーバーのデータを持つ端末も受け入れる
    this.app.db.run("INSERT OR IGNORE INTO meta VALUES ('moved', 1)");
  }
  /** 控えのコマンドに渡す場所。to は、控えの置き場所 */
  places(to: string): { path: string; files: string; to: string; now: number } {
    if (!this.path) this.restore(this.backup()); // コマンドは、ファイルになったデータベースを読む
    return { path: this.path, files: this.files, to, now: this.now };
  }
  /** 控えのコマンドで置き換えたあとに、開き直す */
  reopen(): void {
    this.app = this.#open(this.path);
  }
  /** 控えなしで作り直す。人も端末の登録も、ファイルもない */
  rebuild(): void {
    this.app.close();
    rmSync(this.files, { recursive: true, force: true });
    this.app = this.#open(this.file());
  }
  async device(person: string, options: CloudOptions = {}): Promise<Device> {
    const d = new Device(this, person, options);
    await d.reopen();
    await d.register();
    return d;
  }
  end(): void {
    this.app.close();
    for (const s of this.#stores) s.close();
    rmSync(this.dir, { recursive: true, force: true });
    if (this.failures.length > 0) throw new Error(`サーバーの中で失敗した: ${this.failures.join()}`);
  }
}

export class Device {
  readonly world: World;
  readonly person: string;
  readonly #options: CloudOptions;
  readonly store: Store;
  cloud!: Client;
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
    this.store = options.store ?? (options.mode === 'online' ? new MemoryStore() : world.store());
  }
  /** アプリを開き直す。端末に残したものだけが引き継がれる */
  async reopen(): Promise<void> {
    const options: CloudOptions = {
      store: this.store,
      mergeMs: 0,
      now: () => this.world.now + this.skew,
      newId: () => this.world.bytes(16).toString('hex'),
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
      files: this.files,
      partBytes: PART,
      ...this.#options,
    };
    if (this.cloud instanceof RustCloud) this.cloud.kill();
    this.cloud = this.store instanceof RustStore ? new RustCloud(this.store, options, this.world.random) : await Cloud.open(options);
  }
  /** ファイルの中身の通り道。ほかの通信と同じ失敗をする */
  readonly files: FileTransport = {
    send: async (key, { group, id, part, hash }, body, onSent) => {
      const fault = this.offline ? 'drop_request' : this.fault();
      if (fault === 'drop_request') throw new Error('offline');
      const reply = this.world.part(key, { group, id, n: part, hash }, Buffer.from(await body.arrayBuffer()));
      if (fault === 'drop_reply') throw new Error('offline');
      onSent(body.size);
      return reply;
    },
    receive: async (key, file, from) => {
      const fault = this.offline ? 'drop_request' : this.fault();
      if (fault === 'drop_request') throw new Error('offline');
      const { status, bytes } = this.world.getFile(key, file);
      if (!bytes) return { status, body: null };
      return {
        status,
        body: (async function* () {
          // 途中で切れることもある
          const rest = bytes.subarray(from);
          yield new Uint8Array(rest.subarray(0, rest.length / 2));
          if (fault === 'drop_reply') throw new Error('offline');
          yield new Uint8Array(rest.subarray(rest.length / 2));
        })(),
      };
    },
  };
  /** サーバーが作り直されて、まだ戻していない人なら、作り直し用の番号で登録する */
  async register(): Promise<void> {
    const { accounts } = this.world.app;
    const { code } = accounts.has(this.person) ? accounts.issueCode(this.person)! : accounts.issueRebuild('back');
    await this.cloud.register(code, 'test');
  }
  put(group: string, id: string, data: unknown): Promise<string> {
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
    get state(): number { return a >>> 0; },
    set state(v: number) { a = v; },
    chance: (p: number): boolean => next() < p,
    int: (n: number): number => Math.floor(next() * n),
    bytes: (size: number): Buffer => Buffer.from(Array.from({ length: size }, () => Math.floor(next() * 256))),
    pick: <T>(list: readonly T[]): T => list[Math.floor(next() * list.length)]!,
  };
}
export type Random = ReturnType<typeof random>;

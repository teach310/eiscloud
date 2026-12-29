/** ファイルの中身を、端末に置く、送る、受け取る。どの変更と一緒に送るかは cloud.ts が決める */

import type { BeginResponse, FileRef } from '../shared/protocol.ts';
import { CloudError } from './errors.ts';
import { type Store, type StoredFile, type Tx, fileKey } from './store.ts';
import type { FileTransport, Reply } from './transport.ts';
import { sha256 } from './sha256.ts';

export interface FileView {
  group: string;
  id: string;
  size: number;
  /** サーバーに届いた量。receiving なら、端末に届いた量 */
  done: number;
  /** waiting: 送る順番か、つながるのを待っている。here: 端末にもサーバーにもある */
  state: 'waiting' | 'sending' | 'receiving' | 'here';
  /** full: サーバーに置く場所がない。空けば送る */
  error: 'full' | 'server' | null;
}
export interface OpenOptions {
  /** history や trash で受け取った、前の版のファイル。省くと、いまの件から探す */
  ref?: FileRef;
  onProgress?: (done: number, size: number) => void;
  signal?: AbortSignal;
}

/** cloud.ts が持つもののうち、ここで使うもの */
export interface Host {
  store: Store;
  transport: FileTransport;
  partBytes: number;
  now(): number;
  newId(): string;
  /** いまの登録の鍵。なければ null */
  key(): string | null;
  call(path: string, body: unknown, key: string): Promise<Reply>;
  /** 登録が key のままのときだけ書く */
  writeAs<T>(key: string, fn: (tx: Tx) => Promise<T>): Promise<T>;
  /** まとまりが、いま見えているか */
  visible(tx: Tx, group: string): Promise<boolean>;
  emit(): void;
}

/** 同じ端末の別のタブが送っていれば、任せる。そのタブが閉じられたら、この時間のあとに引き継ぐ */
const LEASE_MS = 15_000;
/** 使う変更がないまま、送らずに残っているファイルを捨てるまで */
const UNUSED_MS = 7 * 24 * 60 * 60 * 1000;
const RETRIES = 5;
/** 同時に受け取る数。サーバーが1台の端末のために持つ量には上限がある */
const RECEIVING = 6;
/** 混んでいると断られたときに、やり直すまで。毎回2倍にする */
const BUSY_MS = 500;

const utf8 = new TextEncoder();
const pause = (ms: number): Promise<void> => new Promise((done) => setTimeout(done, ms));
const pieceKey = (body: string, n: number): string => `${body}#${String(n).padStart(6, '0')}`;
const isFull = (e: unknown): boolean => (e as { name?: string } | null)?.name === 'QuotaExceededError';
const statusError = (status: number): CloudError =>
  new CloudError(status === 401 ? 'unregistered' : status === 404 ? 'no_file' : status === 507 ? 'full' : 'server');

/** 送信待ちの変更と「送れなかった分」が使っているファイル。端末から捨てない */
export async function filesInUse(tx: Tx): Promise<{ outbox: Set<string>; all: Set<string> }> {
  const outbox = new Set<string>();
  for (const { op } of await tx.all('outbox')) if (op.kind === 'put') for (const id of op.files ?? []) outbox.add(fileKey(op.group, id));
  const all = new Set(outbox);
  for (const h of await tx.all('held')) for (const id of h.files ?? []) all.add(fileKey(h.group, id));
  return { outbox, all };
}
/** 使う変更がなくなった、まだ送っていないファイル。すぐには消さず、ここから数えて 7 日残す。付け直すことがあるため */
export async function unlinked(tx: Tx, group: string, ids: readonly string[] | undefined, now: number): Promise<void> {
  for (const id of ids ?? []) {
    const f = await tx.get('files', fileKey(group, id));
    if (f?.state === 'unsent') tx.put('files', { ...f, at: now });
  }
}
/** 自分が足して、サーバーに預けたと分かっていないもの。中身はこの端末にしかないので、まとまりが見えなくなっても残す */
export const onlyHere = (f: StoredFile): boolean => f.added && (f.state === 'adding' || (f.state === 'unsent' && !f.resend));
/** 送っている間に、巻き戻りに気づいた。前のサーバーの返事かもしれないので、使わずに、もう一度尋ねる */
const changed = (now: StoredFile, sent: StoredFile): boolean => now.resend !== sent.resend || now.lost !== sent.lost;

/** 端末の中身を、いまは読めなかった。外には CloudError ではないので、結果は 'error' になる */
class Unreadable extends Error {}
/** 部分の中身を、端末から読む */
const readPiece = (piece: Blob): Promise<ArrayBuffer> =>
  piece.arrayBuffer().catch((cause: unknown) => {
    throw new Unreadable('unreadable', { cause });
  });

export class FileRoom {
  readonly #host: Host;
  /** このタブの目印 */
  readonly #by = Math.random();
  #sending: Promise<boolean> | null = null;
  /** いま送っているファイルと、いまの部分のうち送れた量 */
  #active: { k: string; bytes: number; stop: AbortController } | null = null;
  /** 受け取り始められる残りの数と、順番を待っているもの */
  #slots = RECEIVING;
  readonly #queue = new Set<() => void>();
  readonly #receiving = new Map<string, {
    result: Promise<Blob>;
    done: number;
    watchers: Set<(done: number, size: number) => void>;
    /** 待っている呼び出しの数。みんながやめたら、stop で受け取るのも止める */
    waiting: number;
    stop: AbortController;
  }>();

  constructor(host: Host) {
    this.#host = host;
  }

  // ---- 端末に置く ----

  /** 中身を端末に残してから、ID を返す */
  async add(key: string, group: string, blob: Blob): Promise<string> {
    const { store, now, newId } = this.#host;
    const id = newId();
    const k = fileKey(group, id);
    const row: StoredFile = {
      k, group, id, size: blob.size, hash: null, state: 'adding', body: newId(), added: true, at: now(), sent: 0,
      resend: false, ask: false, denied: false, lost: null, gone: false, check: false, error: null,
    };
    await this.#host.writeAs(key, async (tx) => tx.put('files', row));
    try {
      if (!(await this.#keepBody(pieceKey(row.body, 0), blob, true))) throw new CloudError('device_full');
      await this.#host.writeAs(key, async (tx) => {
        // 待つ間に、端末から全部消したかもしれない
        if (!(await tx.get('files', k))) throw new CloudError('unregistered');
        tx.put('files', { ...row, state: 'unsent' });
      });
    } catch (e) {
      await store.tx('readwrite', async (tx) => tx.del('files', k));
      await this.collect();
      throw e;
    }
    this.#host.emit();
    return id;
  }
  /**
   * 端末の置き場がいっぱいなら、サーバーから取り直せるものを、古い順に捨てる。それでも入らなければ false。
   * mine: 本人が足すもの。受け取っている最中のものも捨てる。捨てても、受け取っている呼び出しには中身を渡せる
   */
  async #keepBody(k: string, blob: Blob, mine: boolean): Promise<boolean> {
    for (;;) {
      try {
        await this.#host.store.bodies.put(k, blob);
        return true;
      } catch (e) {
        if (!isFull(e)) throw e;
        if (!(await this.#evict(k, mine))) return false;
      }
    }
  }
  async #evict(keep: string, mine: boolean): Promise<boolean> {
    const dropped = await this.#host.store.tx('readwrite', async (tx) => {
      const { all } = await filesInUse(tx);
      const busy = (f: StoredFile): number => Number(this.#receiving.has(f.k));
      const [oldest] = (await tx.all('files'))
        .filter((f) => (f.state === 'here' || f.state === 'getting') && (mine || !busy(f)) && !f.lost && !all.has(f.k) && !keep.startsWith(`${f.body}#`))
        .sort((a, b) => busy(a) - busy(b) || a.at - b.at);
      if (oldest) tx.del('files', oldest.k);
      return oldest !== undefined;
    });
    // 捨てるものがなくても、記録のない中身が残っていれば、空く
    return (await this.collect()) || dropped;
  }
  /** どのファイルからも指されていない中身を消す。1つでも消したら true */
  async collect(): Promise<boolean> {
    const { bodies } = this.#host.store;
    // 先に中身の一覧を取る。逆だと、間に足されたファイルの中身を消してしまう
    const keys = await bodies.keys();
    const used = await this.#host.store.tx('readwrite', async (tx) => {
      const used = new Set((await tx.all('files')).map((f) => f.body));
      for (const h of await tx.all('hashes')) if (!used.has(h.k)) tx.del('hashes', h.k);
      return used;
    });
    const unused = keys.filter((k) => !used.has(k.slice(0, k.lastIndexOf('#'))));
    if (unused.length > 0) await bodies.del(unused);
    return unused.length > 0;
  }
  /** 開いたときの片づけ */
  async tidy(): Promise<void> {
    const old = this.#host.now() - UNUSED_MS;
    await this.#host.store.tx('readwrite', async (tx) => {
      const { all } = await filesInUse(tx);
      for (const f of await tx.all('files')) {
        if ((f.state === 'adding' || (f.state === 'unsent' && !f.resend)) && !all.has(f.k) && f.at <= old) tx.del('files', f.k);
      }
    });
    await this.collect();
  }

  async #body(f: StoredFile): Promise<Blob | null> {
    const { bodies } = this.#host.store;
    const pieces: Blob[] = [];
    let size = 0;
    // 足したファイルは1つ、受け取ったファイルは部分ごとに分けて置いてある
    for (let n = 0; size < f.size || n === 0; n++) {
      const piece = await bodies.get(pieceKey(f.body, n));
      if (!piece || (piece.size === 0 && f.size > 0)) return f.size === 0 ? new Blob([]) : null;
      pieces.push(piece);
      size += piece.size;
    }
    return size === f.size ? new Blob(pieces) : null;
  }

  // ---- 送る ----

  /** 送るものがなくなるまで送る。1つでも送り終えたら true。つながらない、登録がない、は例外で返す */
  send(): Promise<boolean> {
    return (this.#sending ??= this.#sendAll().finally(() => (this.#sending = null)));
  }
  async #sendAll(): Promise<boolean> {
    const key = this.#host.key();
    if (!key) throw new CloudError('unregistered');
    const failed = new Set<string>();
    let sent = false;
    let unread: Unreadable | null = null;
    try {
      for (;;) {
        const f = await this.#lease(key, failed);
        if (!f) {
          if (!sent && unread) throw unread;
          return sent;
        }
        try {
          await this.#sendOne(key, f);
          sent = true;
        } catch (e) {
          // 記録も中身も残し、ほかのファイルを続けて、次に頼まれたときにやり直す
          if (e instanceof Unreadable) {
            unread = e;
            failed.add(f.k);
            continue;
          }
          if (!(e instanceof CloudError)) throw e;
          if (e.code === 'offline' || e.code === 'unregistered') throw e;
          failed.add(f.k);
          await this.#update(key, f.k, { error: e.code === 'full' ? 'full' : 'server' });
        } finally {
          this.#active = null;
          this.#host.emit();
        }
      }
    } finally {
      await this.#host.store.tx('readwrite', async (tx) => {
        if (((await tx.get('meta', 'sending'))?.v as { by: number } | undefined)?.by === this.#by) tx.del('meta', 'sending');
      });
    }
  }
  /** 次に送るもの。別のタブが送っていれば、ない */
  #lease(key: string, failed: Set<string>): Promise<StoredFile | undefined> {
    return this.#host.writeAs(key, async (tx) => {
      const { outbox } = await filesInUse(tx);
      const next = (await tx.all('files')).find((f) => f.state === 'unsent' && !f.denied && !failed.has(f.k) && (f.resend || outbox.has(f.k)));
      if (!next || !(await this.#hold(tx))) return undefined;
      // 見えなくなったものは、もう捨てるだけなので、要るかを尋ねない。要る件を、ほかの端末がまだ送り直していないだけかもしれない
      return { ...next, ask: next.ask && !next.gone && !outbox.has(next.k) };
    });
  }
  async #hold(tx: Tx): Promise<boolean> {
    const now = this.#host.now();
    const held = (await tx.get('meta', 'sending'))?.v as { by: number; until: number } | undefined;
    // 時計が大きく戻っても、ずっと待ち続けない
    if (held && held.by !== this.#by && held.until > now && held.until <= now + LEASE_MS) return false;
    tx.put('meta', { k: 'sending', v: { by: this.#by, until: now + LEASE_MS } });
    return true;
  }
  /** 端末のファイルの記録を直す。取りやめていたら false */
  #update(key: string, k: string, change: Partial<StoredFile>): Promise<boolean> {
    return this.#host.writeAs(key, async (tx) => {
      const f = await tx.get('files', k);
      if (!f) return false;
      tx.put('files', { ...f, ...change });
      if (this.#active) await this.#hold(tx);
      return true;
    });
  }

  async #sendOne(key: string, f: StoredFile): Promise<void> {
    const { store, call, partBytes, writeAs } = this.#host;
    const at = { group: f.group, id: f.id };
    const active = { k: f.k, bytes: 0, stop: new AbortController() };
    this.#active = active;
    // 大きなファイルを送る間も、別のタブに引き継がれないようにする
    const beat = setInterval(() => void store.tx('readwrite', (tx) => this.#hold(tx)).catch(() => undefined), LEASE_MS / 3);
    try {
      const body = await this.#body(f);
      if (!body) {
        // 端末から中身がなくなっている。使う変更は、サーバーに断ってもらい、本人に伝わるようにする
        await writeAs(key, async (tx) => tx.del('files', f.k));
        return;
      }
      const count = Math.ceil(f.size / partBytes);
      let hashes = (await store.tx('readonly', (tx) => tx.get('hashes', f.body)))?.list ?? [];
      const read = async (n: number): Promise<{ piece: Blob; hash: string }> => {
        const piece = body.slice(n * partBytes, (n + 1) * partBytes);
        return { piece, hash: (hashes[n] ??= await sha256(new Uint8Array(await readPiece(piece)))) };
      };
      const root = (): Promise<string> => sha256(utf8.encode(hashes.join('')));

      /** 取りやめていたら、サーバーの分も消して終わる。別のタブで取りやめることもある */
      const goOn = async (): Promise<void> => {
        if (!active.stop.signal.aborted && (await store.tx('readonly', (tx) => tx.get('files', f.k)))) return;
        await call('/v1/files/cancel', at, key).catch(() => undefined); // 届かなくても、7日で消える
        throw new CloudError('stopped');
      };

      for (let tries = 0; tries < RETRIES; tries++) {
        await goOn();
        const known = f.hash ?? (hashes.length === count && !hashes.includes(undefined as never) ? await root() : null);
        const begun = await call('/v1/files/begin', { ...at, size: f.size, hash: known, lost: f.lost, ask: f.ask }, key);
        if (begun.status === 404) return void (await this.#refused(key, f));
        if (begun.status === 422) {
          // 前に送りかけたものと、中身が違う。はじめから送り直す
          hashes = [];
          await call('/v1/files/cancel', at, key);
          continue;
        }
        if (begun.status !== 200) throw statusError(begun.status);
        const { done, have, wanted } = begun.body as BeginResponse;
        if (wanted === false) return void (await this.#unwanted(key, f));
        if (done) return void (await this.#sent(key, f, known));
        const there = new Set(have.flatMap(([from, to]) => Array.from({ length: to - from }, (_, i) => from + i)));
        let again = false;
        for (let n = 0; n < count && !again; n++) {
          const { piece, hash } = await read(n);
          if (there.has(n)) continue;
          active.bytes = 0;
          let reply: Reply;
          try {
            reply = await this.#host.transport.send(key, { ...at, part: n, hash }, piece, (bytes) => {
              active.bytes = bytes;
              this.#host.emit();
            }, active.stop.signal);
          } catch {
            await goOn();
            // 中身を読めなくても、通り道は失敗する。端末の中だけで読み直して、つながらないのと分ける
            await readPiece(piece);
            throw new CloudError('offline');
          }
          if (reply.status === 200) {
            there.add(n);
            active.bytes = 0;
            const sent = Math.min(f.size, there.size * partBytes);
            const kept = await writeAs(key, async (tx) => {
              const now = await tx.get('files', f.k);
              if (!now) return false;
              tx.put('files', { ...now, sent, error: null });
              tx.put('hashes', { k: f.body, list: hashes });
              await this.#hold(tx);
              return true;
            });
            if (!kept) await goOn();
            this.#host.emit();
          } else if (reply.status === 404 || reply.status === 409 || reply.status === 422) {
            // 送りかけが期限で消えた、別のタブが同じ部分を送っている、途中で中身が壊れた
            if (reply.status === 409) await pause(500 + Math.random() * 1500);
            again = true;
          } else throw statusError(reply.status);
        }
        if (again) continue;
        await goOn();
        const hash = await root();
        const finished = await call('/v1/files/finish', { ...at, hash }, key);
        if (finished.status === 200) return void (await this.#sent(key, f, hash));
        if (finished.status === 422) {
          hashes = [];
          await call('/v1/files/cancel', at, key);
        } else if (finished.status !== 404 && finished.status !== 409) throw statusError(finished.status);
      }
      throw new CloudError('server');
    } finally {
      clearInterval(beat);
    }
  }
  /** サーバーが預かった。まとまりが見えなくなっていたものは、端末から消す */
  async #sent(key: string, f: StoredFile, hash: string | null): Promise<void> {
    const gone = await this.#host.writeAs(key, async (tx) => {
      const now = await tx.get('files', f.k);
      if (!now || changed(now, f)) return false;
      // まだ送っていない書き込みが使っていても、まとまりが見えないので、どうせ断られる
      if (now.gone) {
        tx.del('files', now.k);
        return true;
      }
      tx.put('files', { ...now, state: 'here', hash: hash ?? now.hash, sent: now.size, resend: false, ask: false, denied: false, lost: null, error: null });
      return false;
    });
    if (gone) await this.collect();
  }

  /** まとまりが見えない。使う変更を先に送ると断られて、本人に伝わる。中身は、預けていないので残す */
  async #refused(key: string, f: StoredFile): Promise<void> {
    await this.#host.writeAs(key, async (tx) => {
      const now = await tx.get('files', f.k);
      if (!now || changed(now, f)) return;
      if (now.gone) tx.del('files', f.k);
      else tx.put('files', { ...now, denied: true, sent: 0 });
    });
    await this.collect();
  }
  /**
   * サーバーになく、使う版もない。自分が足したものは、書く前のことがあるので、まだ送っていないものとして 7 日残す。
   * 受け取ったものは、ただの控えなので、置き場が足りなければ捨ててよい
   */
  async #unwanted(key: string, f: StoredFile): Promise<void> {
    await this.#host.writeAs(key, async (tx) => {
      const now = await tx.get('files', f.k);
      if (!now || changed(now, f) || now.gone) return;
      tx.put('files', { ...now, state: f.added ? 'unsent' : 'here', resend: false, ask: false, lost: null, sent: 0, at: this.#host.now() });
    });
  }

  /** いまこのタブが送っているなら、止める。サーバーの分は、止まってから消す */
  abort(k: string): boolean {
    if (this.#active?.k !== k) return false;
    this.#active.stop.abort();
    return true;
  }

  // ---- 受け取る ----

  /** 端末にあればそれを、なければサーバーから受け取って返す */
  async open(key: string, group: string, ref: FileRef, o: OpenOptions): Promise<Blob> {
    const k = fileKey(group, ref.id);
    const had = await this.#host.store.tx('readwrite', async (tx) => {
      const f = await tx.get('files', k);
      if (!f || f.gone || (f.state !== 'here' && f.state !== 'unsent') || (f.hash !== null && f.hash !== ref.hash)) return undefined;
      tx.put('files', { ...f, at: this.#host.now() });
      return f;
    });
    const body = had && (await this.#body(had));
    if (body) return body;
    if (ref.missing) throw new CloudError('no_file');

    if (o.signal?.aborted) throw new CloudError('offline');

    // 同じファイルを2回開いたら、1回だけ受け取る
    let going = this.#receiving.get(k);
    if (!going) {
      const stop = new AbortController();
      const now = { done: 0, watchers: new Set<(done: number, size: number) => void>(), waiting: 0, stop, result: null as unknown as Promise<Blob> };
      now.result = this.#inTurn(stop.signal, () => this.#receive(key, group, ref, stop.signal, (done) => {
        now.done = done;
        for (const watch of now.watchers) watch(done, ref.size);
        this.#host.emit();
      })).finally(() => {
        if (this.#receiving.get(k) === now) this.#receiving.delete(k);
      });
      this.#receiving.set(k, (going = now));
    }
    const now = going;
    if (o.onProgress) now.watchers.add(o.onProgress);
    now.waiting++;
    let leave = (): void => undefined;
    const left = new Promise<never>((_, fail) => (leave = () => fail(new CloudError('offline'))));
    o.signal?.addEventListener('abort', leave);
    try {
      return await Promise.race([now.result, left]);
    } finally {
      o.signal?.removeEventListener('abort', leave);
      if (o.onProgress) now.watchers.delete(o.onProgress);
      // やめたのがこの呼び出しだけなら、ほかの呼び出しのために続ける
      if (--now.waiting === 0 && this.#receiving.get(k) === now) {
        this.#receiving.delete(k);
        now.stop.abort();
      }
    }
  }
  /** 同時に受け取る数を絞る。待っている間に止めたら、つながらないときと同じに終わる */
  async #inTurn<T>(signal: AbortSignal, fn: () => Promise<T>): Promise<T> {
    if (this.#slots > 0) this.#slots--;
    else {
      await new Promise<void>((go, fail) => {
        const start = (): void => {
          signal.removeEventListener('abort', stop);
          go();
        };
        const stop = (): void => {
          this.#queue.delete(start);
          fail(new CloudError('offline'));
        };
        if (signal.aborted) return stop();
        signal.addEventListener('abort', stop, { once: true });
        this.#queue.add(start);
      });
    }
    try {
      return await fn();
    } finally {
      const [next] = this.#queue;
      if (next) {
        this.#queue.delete(next);
        next();
      } else this.#slots++;
    }
  }
  async #receive(key: string, group: string, ref: FileRef, signal: AbortSignal, onProgress: (done: number) => void): Promise<Blob> {
    const { store, partBytes, writeAs, now } = this.#host;
    const k = fileKey(group, ref.id);
    // 2つのタブが同時に受け取っても、同じ名前に同じ中身を書くだけになる
    const body = `${k}/${ref.hash}`;
    const row: StoredFile = {
      k, group, id: ref.id, size: ref.size, hash: ref.hash, state: 'getting', body, added: false, at: now(), sent: ref.size,
      resend: false, ask: false, denied: false, lost: null, gone: false, check: false, error: null,
    };
    const hashes = await writeAs(key, async (tx) => {
      const old = await tx.get('files', k);
      if (old?.state === 'unsent') throw new CloudError('no_file');
      tx.put('files', row);
      return old?.body === body ? ((await tx.get('hashes', body))?.list ?? []) : [];
    });
    const pieces: Blob[] = [];
    // 前に受け取ったところまでは、もう一度受け取らない
    for (let n = 0; n < hashes.length; n++) {
      const piece = await store.bodies.get(pieceKey(body, n));
      if (!piece || piece.size !== Math.min(partBytes, ref.size - n * partBytes)) break;
      pieces.push(piece);
    }
    hashes.length = pieces.length;
    let done = pieces.reduce((sum, p) => sum + p.size, 0);
    onProgress(done);
    /** 端末に置けなければ、残さずに渡すだけにする */
    let keeping = true;
    const drop = async (): Promise<void> => {
      await store.tx('readwrite', async (tx) => {
        const f = await tx.get('files', k);
        if (f?.state === 'getting') tx.del('files', k);
      });
      await this.collect();
    };
    const keep = async (chunks: Uint8Array<ArrayBuffer>[]): Promise<void> => {
      const piece = new Blob(chunks);
      hashes.push(await sha256(new Uint8Array(await piece.arrayBuffer())));
      const n = pieces.push(piece) - 1;
      if (!keeping) return;
      keeping = await this.#keepBody(pieceKey(body, n), piece, false);
      if (!keeping) return drop();
      keeping = await writeAs(key, async (tx) => {
        // 置き場を空けるために捨てられたか、まとまりが見えなくなった。あとは残さない
        if ((await tx.get('files', k))?.body !== body) return false;
        tx.put('hashes', { k: body, list: hashes });
        return true;
      });
      if (!keeping) return void (await this.collect());
      // 端末に置いたほうを使う。受け取った分が、メモリにたまらないように
      pieces[n] = (await store.bodies.get(pieceKey(body, n))) ?? piece;
    };

    if (done < ref.size) {
      const ask = () => this.#host.transport.receive(key, { group, id: ref.id, hash: ref.hash }, done, signal).catch(() => {
        throw new CloudError('offline');
      });
      let res = await ask();
      for (let n = 0; res.status === 503 && n < RETRIES; n++) {
        await pause(BUSY_MS * 2 ** n * (0.5 + Math.random() / 2));
        res = await ask();
      }
      if (!res.body) throw statusError(res.status);
      let chunks: Uint8Array<ArrayBuffer>[] = [];
      let size = 0;
      const next = res.body[Symbol.asyncIterator]();
      for (;;) {
        const got = await next.next().catch(() => {
          throw new CloudError('offline');
        });
        if (got.done) break;
        for (let chunk = got.value; chunk.length > 0;) {
          const part = chunk.subarray(0, partBytes - size);
          chunks.push(part);
          size += part.length;
          chunk = chunk.subarray(part.length);
          if (size < partBytes) continue;
          await keep(chunks);
          [chunks, size] = [[], 0];
        }
        onProgress((done += got.value.length));
      }
      if (size > 0) await keep(chunks);
      if (done < ref.size) throw new CloudError('offline');
    }
    if (done !== ref.size || (await sha256(utf8.encode(hashes.join('')))) !== ref.hash) {
      await drop();
      throw new CloudError('server');
    }
    let kept = false;
    try {
      kept = await writeAs(key, async (tx) => {
        const f = keeping ? await tx.get('files', k) : undefined;
        if (f?.state === 'getting') tx.put('files', { ...f, state: 'here' });
        // 端末に残せなかった。置き場が足りないだけなら渡す。待つ間に、まとまりが見えなくなったのなら、渡さない
        if (!f && !(await this.#host.visible(tx, group))) throw new CloudError('not_found');
        return f !== undefined;
      });
    } finally {
      if (!kept) await this.collect();
    }
    return new Blob(pieces);
  }

  // ---- 見せる ----

  view(files: StoredFile[]): FileView[] {
    const out: FileView[] = [];
    for (const f of files) {
      if (f.gone || f.state === 'adding') continue;
      const receiving = this.#receiving.get(f.k);
      if (f.state === 'getting' && !receiving) continue;
      const active = this.#active?.k === f.k ? this.#active : null;
      out.push({
        group: f.group, id: f.id, size: f.size, error: f.error,
        done: receiving ? receiving.done : Math.min(f.size, f.sent + (active?.bytes ?? 0)),
        state: receiving ? 'receiving' : f.state === 'here' || f.ask ? 'here' : active ? 'sending' : 'waiting',
      });
    }
    return out;
  }
}

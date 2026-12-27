/** サーバーとのやりとり。つながらなければ例外を投げる */

export interface Reply {
  status: number;
  body: unknown;
  /** 401 のときの、サーバーの目印（x-eiscloud） */
  server?: string | null;
}
export type Transport = (path: string, key: string | null, body: unknown) => Promise<Reply>;

export interface PartInfo {
  group: string;
  id: string;
  /** 何番目の部分か */
  part: number;
  hash: string;
}
/** ファイルの中身のやりとり。中身は URL や JSON に入れない */
export interface FileTransport {
  /** onSent には、この部分のうち送れた量を渡す */
  send(key: string, info: PartInfo, body: Blob, onSent: (bytes: number) => void, signal: AbortSignal): Promise<Reply>;
  /** from バイト目から終わりまで。受け取れないときは、中身の代わりに null */
  receive(key: string, file: { group: string; id: string; hash: string }, from: number, signal: AbortSignal): Promise<{
    status: number;
    body: AsyncIterable<Uint8Array<ArrayBuffer>> | null;
  }>;
}

/** 少しも進まない時間の上限。全体の長さでは切らない。遅い回線で、大きいものを送れなくなるため */
const SILENT_MS = 60_000;

/** tick を呼ばないまま SILENT_MS がたつか、signal が切れたら、切れる合図 */
function patience(signal: AbortSignal): { signal: AbortSignal; tick: () => void; done: () => void } {
  const own = new AbortController();
  let timer: ReturnType<typeof setTimeout>;
  const tick = (): void => {
    clearTimeout(timer);
    timer = setTimeout(() => own.abort(), SILENT_MS);
  };
  const stop = (): void => own.abort();
  signal.addEventListener('abort', stop);
  if (signal.aborted) stop();
  tick();
  return {
    signal: own.signal, tick,
    done: () => {
      clearTimeout(timer);
      signal.removeEventListener('abort', stop);
    },
  };
}

export function httpTransport(url: string): Transport {
  return async (path, key, body) => {
    const res = await fetch(url + path, {
      method: 'POST',
      headers: { 'content-type': 'application/json', ...(key ? { authorization: `Bearer ${key}` } : {}) },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(30_000),
      credentials: 'omit',
      redirect: 'error',
      cache: 'no-store',
    });
    return { status: res.status, body: await res.json(), server: res.headers.get('x-eiscloud') };
  };
}

const parse = (text: string): unknown => {
  try {
    return JSON.parse(text);
  } catch {
    return {};
  }
};

export function httpFiles(url: string): FileTransport {
  return {
    send: async (key, info, body, onSent, signal) => {
      const headers = {
        authorization: `Bearer ${key}`, 'content-type': 'application/octet-stream',
        'x-group': info.group, 'x-file': info.id, 'x-part': String(info.part), 'x-hash': info.hash,
      };
      const wait = patience(signal);
      try {
        // fetch では、送れた量が分からない。分からないと、遅いだけなのか止まっているのかも分からない
        if ('XMLHttpRequest' in globalThis) {
          return await new Promise<Reply>((resolve, reject) => {
            const x = new XMLHttpRequest();
            const stop = (): void => x.abort();
            x.open('POST', `${url}/v1/files/part`);
            for (const [name, value] of Object.entries(headers)) x.setRequestHeader(name, value);
            x.upload.onprogress = (e) => {
              wait.tick();
              onSent(e.loaded);
            };
            x.onload = () => resolve({ status: x.status, body: parse(x.responseText) });
            x.onerror = x.onabort = () => reject(new Error('offline'));
            wait.signal.addEventListener('abort', stop);
            if (wait.signal.aborted) return reject(new Error('offline'));
            x.send(body);
          });
        }
        const res = await fetch(`${url}/v1/files/part`, { method: 'POST', headers, body, signal: wait.signal, redirect: 'error' });
        return { status: res.status, body: parse(await res.text()) };
      } finally {
        wait.done();
      }
    },
    receive: async (key, file, from, signal) => {
      const wait = patience(signal);
      let res: Response;
      try {
        res = await fetch(`${url}/v1/files/get`, {
          headers: {
            authorization: `Bearer ${key}`, 'x-group': file.group, 'x-file': file.id, 'x-hash': file.hash,
            ...(from > 0 ? { range: `bytes=${from}-` } : {}),
          },
          signal: wait.signal, credentials: 'omit', redirect: 'error', cache: 'no-store',
        });
      } catch (e) {
        wait.done();
        throw e;
      }
      // 続きを頼んだのに、はじめから返ってきたら、使わない
      if (res.status !== (from > 0 ? 206 : 200) || !res.body) {
        wait.done();
        await res.body?.cancel().catch(() => undefined);
        return { status: res.ok ? 500 : res.status, body: null };
      }
      const reader = res.body.getReader();
      return {
        status: 200,
        body: (async function* () {
          try {
            for (;;) {
              const { done, value } = await reader.read();
              if (done) return;
              wait.tick();
              yield value;
            }
          } finally {
            wait.done();
            void reader.cancel().catch(() => undefined);
          }
        })(),
      };
    },
  };
}

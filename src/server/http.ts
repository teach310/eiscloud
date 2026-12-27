import { type IncomingMessage, type Server, type ServerResponse, createServer } from 'node:http';
import { LIMITS } from '../shared/protocol.ts';
import { App, BAD_REQUEST, type Reply, ROUTES, UNAUTHORIZED } from './app.ts';

export type Log = (entry: Record<string, string | number>) => void;

const SWEEP_MS = 60 * 60 * 1000;
const REGISTER_BYTES = 4096;

class TooLarge extends Error {}

async function readBody(req: IncomingMessage, limit: number): Promise<unknown> {
  if (Number(req.headers['content-length'] ?? 0) > limit) throw new TooLarge();
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req as AsyncIterable<Buffer>) {
    size += chunk.length;
    if (size > limit) throw new TooLarge();
    chunks.push(chunk);
  }
  return JSON.parse(Buffer.concat(chunks).toString('utf8'));
}

async function respond(app: App, req: IncomingMessage): Promise<Reply> {
  const path = req.url ?? '';
  if (path === '/v1/register' && req.method === 'POST') {
    const body = await readBody(req, REGISTER_BYTES).catch(() => null);
    return app.register(body);
  }
  if (!app.caller(req.headers.authorization)) return UNAUTHORIZED;
  if (req.method !== 'POST') return { status: 404, body: { error: 'not_found' } };
  let body: unknown;
  try {
    body = await readBody(req, LIMITS.bodyBytes);
  } catch (e) {
    return e instanceof TooLarge ? { status: 413, body: { error: 'too_large' } } : BAD_REQUEST;
  }
  // 本文を待つ間に端末が外されたかもしれないので、もう一度見る
  const me = app.caller(req.headers.authorization);
  return me ? app.handle(path, me, body) : UNAUTHORIZED;
}

/** エラーの message には預かったデータの切れ端が入ることがあるので、種類だけを書く */
const errorKind = (e: unknown): string => {
  if (!(e instanceof Error)) return 'unknown';
  const code = (e as { code?: unknown }).code;
  return typeof code === 'string' ? `${e.name}:${code}` : e.name;
};

export function requestHandler(app: App, log: Log) {
  return async (req: IncomingMessage, res: ServerResponse): Promise<void> => {
    const started = performance.now();
    let reply: Reply;
    try {
      reply = await respond(app, req);
    } catch (e) {
      log({ event: 'error', kind: errorKind(e) });
      reply = { status: 500, body: { error: 'internal' } };
    }
    const body = JSON.stringify(reply.body);
    res.writeHead(reply.status, {
      'content-type': 'application/json; charset=utf-8',
      'content-length': Buffer.byteLength(body),
      'cache-control': 'no-store',
      'x-content-type-options': 'nosniff',
      // 本文を読み切らずに断ったときに、残りを次のリクエストと取り違えないようにする
      ...(req.complete ? {} : { connection: 'close' }),
    });
    res.end(body);
    const path = req.url ?? '';
    log({
      event: 'request', route: ROUTES.has(path) ? path : 'other', status: reply.status,
      ms: Math.round(performance.now() - started),
    });
  };
}

export interface Running {
  app: App;
  server: Server;
  port: number;
  close(): Promise<void>;
}

/** 待ち受けに成功してからデータベースを開く。二重に起動しても、動いているほうの世代を変えない */
export function listen(opts: { db: string; host: string; port: number; log: Log }): Promise<Running> {
  return new Promise((resolve, reject) => {
    let handler: ReturnType<typeof requestHandler> | undefined;
    const server = createServer((req, res) => void handler!(req, res));
    server.requestTimeout = 60_000;
    server.headersTimeout = 10_000;
    server.maxConnections = 200;
    server.once('error', reject);
    server.listen(opts.port, opts.host, () => {
      try {
        const app = new App(opts.db);
        handler = requestHandler(app, opts.log);
        const timer = setInterval(() => {
          try {
            app.room.sweep();
          } catch (e) {
            opts.log({ event: 'error', kind: errorKind(e) });
          }
        }, SWEEP_MS);
        const address = server.address();
        resolve({
          app,
          server,
          port: typeof address === 'object' && address ? address.port : opts.port,
          close: () =>
            new Promise((done) => {
              clearInterval(timer);
              server.close(() => {
                app.close();
                done();
              });
              server.closeIdleConnections();
            }),
        });
      } catch (e) {
        server.close();
        reject(e);
      }
    });
  });
}

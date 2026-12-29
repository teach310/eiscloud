import { generateKeyPairSync, type KeyObject, sign } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { type AddressInfo, connect, type Socket } from 'node:net';
import { createServer, type TlsOptions } from 'node:tls';
import { DAY } from './harness.ts';

// 証明書（X.509）を、その場で組み立てる。鍵も証明書も、リポジトリに置かない

const der = (tag: number, ...parts: (Buffer | string)[]): Buffer => {
  const body = Buffer.concat(parts.map((x) => (typeof x === 'string' ? Buffer.from(x, 'hex') : x)));
  const n = body.length;
  return Buffer.concat([Buffer.from(n < 128 ? [tag, n] : n < 256 ? [tag, 0x81, n] : [tag, 0x82, n >> 8, n & 255]), body]);
};
const [seq, set, oid] = [0x30, 0x31, 0x06];
const ECDSA_SHA256 = der(seq, der(oid, '2a8648ce3d040302'));
const name = (cn: string): Buffer => der(seq, der(set, der(seq, der(oid, '550403'), der(0x0c, Buffer.from(cn)))));
const time = (ms: number): Buffer => der(0x18, Buffer.from(new Date(ms).toISOString().replace(/[-:T]|\.\d+/g, '')));
/** 重要（critical）な拡張 */
const extension = (id: string, value: Buffer): Buffer => der(seq, der(oid, id), '0101ff', der(0x04, value));
let serial = 1;

/** 試験のたびに作る認証局 */
export class Authority {
  readonly #key: KeyObject;
  /** 端末に信じさせる証明書のファイル（DER） */
  readonly ca: string;
  constructor(file: string) {
    const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
    this.#key = privateKey;
    this.ca = file;
    writeFileSync(file, this.#issue('test ca', publicKey, DAY, extension('551d13', der(seq, '0101ff')))); // 認証局である
  }
  #issue(cn: string, key: KeyObject, last: number, ...extensions: Buffer[]): Buffer {
    const now = Date.now();
    const body = der(
      seq, der(0xa0, '020102'), der(0x02, Buffer.from([serial++])), ECDSA_SHA256, name('test ca'), der(seq, time(now - DAY), time(now + last)), name(cn),
      key.export({ type: 'spki', format: 'der' }), der(0xa3, der(seq, ...extensions)),
    );
    return der(seq, body, ECDSA_SHA256, der(0x03, '00', sign('sha256', body, this.#key)));
  }
  /** この名前のサーバーの証明書。last は、いまから切れるまで（ミリ秒）。負なら、もう切れている */
  server(host: string, last = DAY): { key: string; cert: string } {
    const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
    const cert = this.#issue(host, publicKey, last, extension('551d11', der(seq, der(0x82, Buffer.from(host)))));
    return {
      key: privateKey.export({ type: 'pkcs8', format: 'pem' }) as string,
      cert: `-----BEGIN CERTIFICATE-----\n${cert.toString('base64').replace(/.{64}/g, '$&\n')}\n-----END CERTIFICATE-----\n`,
    };
  }
}

/** https で受けて、http のサーバーへ渡す。delay は、片道にかける時間（ミリ秒） */
export async function front(to: number, options: TlsOptions, delay = 0) {
  let [connections, bytes] = [0, 0];
  const all = new Set<Socket>();
  const pass = (from: Socket, other: Socket, count: boolean) => {
    from.on('data', (b: Buffer) => {
      if (count) bytes += b.length;
      if (delay === 0) return void (other.write(b) || (from.pause(), other.once('drain', () => from.resume())));
      setTimeout(() => other.write(b), delay);
    });
    from.on('end', () => setTimeout(() => other.end(), delay)).on('error', () => other.destroy()).on('close', () => setTimeout(() => other.destroy(), delay));
  };
  const server = createServer(options, (s) => {
    const back = connect(to, '127.0.0.1');
    for (const x of [s, back]) all.add(x);
    pass(s, back, true);
    pass(back, s, false);
  });
  server.on('connection', () => connections++).on('tlsClientError', () => undefined);
  await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
  return {
    port: (server.address() as AddressInfo).port,
    /** 受けた接続の数と、暗号を解いて読めた量 */
    seen: () => ({ connections, bytes }),
    close: () => {
      for (const s of all) s.destroy();
      server.close();
    },
  };
}

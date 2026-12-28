import { createCipheriv, createDecipheriv, createHash, createHmac } from 'node:crypto';

// docs/design.md の「控えの暗号」だけを見て書いた、控えの開け方。サーバーのプログラムは使わない。
// サーバーの側（server/src/seal.rs）を変えて、ここで開けなくなったら、前の控えが開けなくなったということ

/** 試験用の鍵。元は「eiscloud test key, not a secret!」という文字。本物の控えには使わない */
export const TEST_KEY = 'CNMQ-6RVC-DXTP-883M-CNSQ-883B-CNWJ-R83E-DXT2-0R90-EDJP-6WK5-EGGN-7MHM';
const LETTERS = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
const EXTRA = 40;
export type Kind = 'mark' | 'list' | 'database' | 'file';

const rotate = (x: number, n: number): number => (x << n) | (x >>> (32 - n));
/** draft-irtf-cfrg-xchacha-03 の 2.2。乱数の前半から、部分ごとの鍵を作る */
function hchacha20(key: Buffer, nonce: Buffer): Buffer {
  const s = [0x61707865, 0x3320646e, 0x79622d32, 0x6b206574];
  for (let i = 0; i < 8; i++) s.push(key.readInt32LE(i * 4));
  for (let i = 0; i < 4; i++) s.push(nonce.readInt32LE(i * 4));
  const quarter = (a: number, b: number, c: number, d: number): void => {
    for (const [x, y] of [[16, 12], [8, 7]] as const) {
      s[a] = (s[a]! + s[b]!) | 0;
      s[d] = rotate(s[d]! ^ s[a]!, x);
      s[c] = (s[c]! + s[d]!) | 0;
      s[b] = rotate(s[b]! ^ s[c]!, y);
    }
  };
  for (let i = 0; i < 10; i++) {
    for (let n = 0; n < 4; n++) quarter(n, 4 + n, 8 + n, 12 + n);
    for (let n = 0; n < 4; n++) quarter(n, 4 + ((n + 1) % 4), 8 + ((n + 2) % 4), 12 + ((n + 3) % 4));
  }
  const out = Buffer.alloc(32);
  [0, 1, 2, 3, 12, 13, 14, 15].forEach((from, i) => out.writeInt32LE(s[from]!, i * 4));
  return out;
}
const inner = (key: Buffer, nonce: Buffer): [Buffer, Buffer] => [hchacha20(key, nonce.subarray(0, 16)), Buffer.concat([Buffer.alloc(4), nonce.subarray(16)])];
export function seal(key: Buffer, nonce: Buffer, label: Buffer, bytes: Buffer): Buffer {
  const cipher = createCipheriv('chacha20-poly1305', ...inner(key, nonce), { authTagLength: 16 });
  cipher.setAAD(label, { plaintextLength: bytes.length });
  return Buffer.concat([nonce, cipher.update(bytes), cipher.final(), cipher.getAuthTag()]);
}
/** 開けなければ、例外になる */
function open(key: Buffer, label: Buffer, bytes: Buffer): Buffer {
  const cipher = createDecipheriv('chacha20-poly1305', ...inner(key, bytes.subarray(0, 24)), { authTagLength: 16 });
  cipher.setAAD(label, { plaintextLength: bytes.length - EXTRA });
  cipher.setAuthTag(bytes.subarray(-16));
  return Buffer.concat([cipher.update(bytes.subarray(24, -16)), cipher.final()]);
}
const sha = (b: Buffer | string): Buffer => createHash('sha256').update(b).digest();
/** 部分ごとのハッシュを16進で並べたもののハッシュ */
export const rootOf = (bytes: Buffer, part: number): string => {
  const all = createHash('sha256');
  for (let at = 0; at < bytes.length; at += part) all.update(sha(bytes.subarray(at, at + part)).toString('hex'));
  return all.digest('hex');
};
export function label(kind: Kind, name: string | Buffer, size: number, hash: string | null, n: number): Buffer {
  const head = Buffer.alloc(18 + 1 + 16 + 8);
  head.write('eiscloud backup 1\n');
  head[18] = { mark: 1, list: 2, database: 3, file: 4 }[kind];
  head.set(Buffer.from(name), 19);
  head.writeBigUInt64BE(BigInt(size), 35);
  const last = Buffer.alloc(8);
  last.writeBigUInt64BE(BigInt(n));
  return Buffer.concat([head, hash === null ? Buffer.alloc(32) : Buffer.from(hash, 'hex'), last]);
}

export class Opener {
  readonly raw: Buffer;
  readonly #seal: Buffer;
  readonly #name: Buffer;
  readonly id: string;

  constructor(text: string = TEST_KEY) {
    let bits = 0n;
    for (const c of text.replace(/[^0-9A-Z]/g, '')) bits = (bits << 5n) | BigInt(LETTERS.indexOf(c));
    const bytes = Buffer.from(bits.toString(16).padStart(70, '0'), 'hex');
    this.raw = bytes.subarray(0, 32);
    if (!sha(Buffer.concat([Buffer.from('eiscloud backup key 1\n'), this.raw])).subarray(0, 3).equals(bytes.subarray(32))) throw new Error('鍵の文字が違う');
    const derived = (what: string) => createHmac('sha256', this.raw).update(`eiscloud backup 1 ${what}\u0001`).digest();
    [this.#seal, this.#name] = [derived('seal'), derived('name')];
    this.id = derived('id').subarray(0, 16).toString('hex');
  }
  /** 元の名前（16進の 32 文字）から、控えの files/ の中の名前を作る */
  name(id: string): string {
    return createHmac('sha256', this.#name).update(Buffer.from(id, 'hex')).digest('hex').slice(0, 32);
  }
  /** size は元の大きさ。一覧と印では、置いてある大きさから分かる */
  open(kind: Kind, name: string | Buffer, hash: string | null, part: number, bytes: Buffer): Buffer {
    const whole = part + EXTRA;
    const count = Math.max(1, Math.ceil(bytes.length / whole));
    const size = bytes.length - count * EXTRA;
    return Buffer.concat(Array.from({ length: count }, (_, n) => open(this.#seal, label(kind, name, size, hash, n), bytes.subarray(n * whole, (n + 1) * whole))));
  }
  sealed(kind: Kind, name: string | Buffer, hash: string | null, n: number, size: number, bytes: Buffer, nonce: Buffer): Buffer {
    return seal(this.#seal, nonce, label(kind, name, size, hash, n), bytes);
  }
}

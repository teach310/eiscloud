/**
 * SHA-256。http のページでは crypto.subtle が使えないので、同じ結果になる計算を自分で持つ。
 * 使えるページでは、速いほう（crypto.subtle）を使う。
 */

// 計算が速くなるように、符号つきで持つ
const K = new Int32Array(64);
const START = new Int32Array(8);
{
  // 素数の平方根と立方根の、小数部分の先頭 32 ビット
  const top = (x: number): number => Math.floor((x - Math.floor(x)) * 2 ** 32);
  for (let n = 2, i = 0; i < 64; n++) {
    let prime = true;
    for (let d = 2; d * d <= n; d++) if (n % d === 0) prime = false;
    if (!prime) continue;
    if (i < 8) START[i] = top(Math.sqrt(n));
    K[i++] = top(Math.cbrt(n));
  }
}

class Sha256 {
  readonly #h = START.slice();
  readonly #w = new Int32Array(64);

  /** 64 バイトの倍数だけを渡す */
  blocks(b: Uint8Array): void {
    // 大きなファイルの速さを決める所なので、配列を作る書き方をしない
    const h = this.#h;
    const w = this.#w;
    for (let at = 0; at < b.length; at += 64) {
      for (let i = 0, p = at; i < 16; i++, p += 4) w[i] = (b[p]! << 24) | (b[p + 1]! << 16) | (b[p + 2]! << 8) | b[p + 3]!;
      for (let i = 16; i < 64; i++) {
        const x = w[i - 15]!;
        const y = w[i - 2]!;
        const s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
        const s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
        w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) | 0;
      }
      let a = h[0]!;
      let b1 = h[1]!;
      let c = h[2]!;
      let d = h[3]!;
      let e = h[4]!;
      let f = h[5]!;
      let g = h[6]!;
      let k = h[7]!;
      for (let i = 0; i < 64; i++) {
        const s1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
        const t1 = (k + s1 + ((e & f) ^ (~e & g)) + K[i]! + w[i]!) | 0;
        const s0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
        const t2 = (s0 + ((a & b1) ^ (a & c) ^ (b1 & c))) | 0;
        k = g;
        g = f;
        f = e;
        e = (d + t1) | 0;
        d = c;
        c = b1;
        b1 = a;
        a = (t1 + t2) | 0;
      }
      h[0] = h[0]! + a;
      h[1] = h[1]! + b1;
      h[2] = h[2]! + c;
      h[3] = h[3]! + d;
      h[4] = h[4]! + e;
      h[5] = h[5]! + f;
      h[6] = h[6]! + g;
      h[7] = h[7]! + k;
    }
  }
  /** 残り（64 バイトより短い）と、全体の長さ */
  end(rest: Uint8Array, length: number): string {
    const last = new Uint8Array(rest.length < 56 ? 64 : 128);
    last.set(rest);
    last[rest.length] = 0x80;
    const view = new DataView(last.buffer);
    view.setUint32(last.length - 8, Math.floor(length / 2 ** 29));
    view.setUint32(last.length - 4, (length * 8) >>> 0);
    this.blocks(last);
    return hex(this.#h);
  }
}
const hex = (words: Int32Array): string => Array.from(words, (w) => (w >>> 0).toString(16).padStart(8, '0')).join('');

/** 続けて計算する量。これごとに画面へ順番を返し、固まって見えないようにする */
const SLICE = 1024 * 1024;

/** crypto.subtle を使わない計算 */
export async function plainSha256(bytes: Uint8Array): Promise<string> {
  const h = new Sha256();
  const whole = bytes.length - (bytes.length % 64);
  for (let at = 0; at < whole; at += SLICE) {
    if (at > 0) await new Promise((next) => setTimeout(next));
    h.blocks(bytes.subarray(at, Math.min(at + SLICE, whole)));
  }
  return h.end(bytes.subarray(whole), bytes.length);
}
export async function sha256(bytes: Uint8Array<ArrayBuffer>): Promise<string> {
  const subtle = globalThis.crypto?.subtle as SubtleCrypto | undefined;
  if (!subtle) return plainSha256(bytes);
  const words = new DataView(await subtle.digest('SHA-256', bytes));
  return hex(Int32Array.from({ length: 8 }, (_, i) => words.getInt32(i * 4)));
}

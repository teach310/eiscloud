import { createHash } from 'node:crypto';
import type { CodeResponse, DeviceInfo, Person, RegisterResponse } from '../shared/protocol.ts';
import { type Db, type RandomBytes, secureRandom } from './db.ts';

export const CODE_TTL_MS = 10 * 60 * 1000;
/** 登録番号の打ち間違いを、全体でこの回数まで許す（CODE_TTL_MS ごと） */
export const MAX_BAD_CODES = 20;

/** 見間違えやすい I L O U を除いた 32 文字。8 桁で 40 ビット */
const ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
const CODE_LENGTH = 8;

const sha256 = (s: string): string => createHash('sha256').update(s).digest('hex');

export interface Caller {
  device: string;
  /** 画面の単位。端末にデータを残さない動きではタブごとに違い、残す動きでは device と同じ */
  screen: string;
  person: string;
  admin: boolean;
}

/** 人、端末、登録番号 */
export class Accounts {
  readonly #db: Db;
  readonly #now: () => number;
  readonly #random: RandomBytes;
  #bad: number[] = [];

  constructor(db: Db, now: () => number, random: RandomBytes = secureRandom) {
    this.#db = db;
    this.#now = now;
    this.#random = random;
  }

  /** 人と端末の ID。コマンドの引数に使うので「-」で始まらない形にする */
  #newId(): string {
    return this.#random(12).toString('hex');
  }

  authenticate(key: string): Caller | null {
    const row = this.#db.get<{ device: string; person: string; admin: number }>(
      `SELECT d.id AS device, d.person, p.admin FROM devices d JOIN people p ON p.id = d.person
       WHERE d.key_hash = ?`,
      sha256(key),
    );
    return row ? { device: row.device, screen: row.device, person: row.person, admin: row.admin === 1 } : null;
  }

  addPerson(name: string, admin: boolean, id = this.#newId()): Person {
    this.#db.run('INSERT INTO people VALUES (?, ?, ?, ?)', id, name, admin ? 1 : 0, this.#now());
    return { id, name };
  }
  people(): (Person & { admin: boolean })[] {
    return this.#db
      .all<{ id: string; name: string; admin: number }>('SELECT id, name, admin FROM people ORDER BY created_at, id')
      .map((p) => ({ id: p.id, name: p.name, admin: p.admin === 1 }));
  }

  /** 番号を発行する。同じ人の前の番号は使えなくなる。知らない人なら null */
  issueCode(person: string): CodeResponse | null {
    // 文字が 32 種類なので、1バイトの余りを取っても偏らない
    const code = Array.from(this.#random(CODE_LENGTH), (b) => ALPHABET[b % ALPHABET.length]).join('');
    const expiresAt = this.#now() + CODE_TTL_MS;
    return this.#db.tx(() => {
      if (!this.#db.get('SELECT 1 FROM people WHERE id = ?', person)) return null;
      this.#db.run('DELETE FROM codes WHERE person = ? OR expires_at <= ?', person, this.#now());
      this.#db.run('INSERT INTO codes VALUES (?, ?, ?)', sha256(code), person, expiresAt);
      return { code: `${code.slice(0, 4)}-${code.slice(4)}`, person, expiresAt };
    });
  }

  register(rawCode: string, name: string): RegisterResponse | 'bad_code' | 'throttled' {
    const now = this.#now();
    this.#bad = this.#bad.filter((t) => t > now - CODE_TTL_MS);
    if (this.#bad.length >= MAX_BAD_CODES) return 'throttled';
    const code = rawCode.toUpperCase().replace(/[\s-]/g, '').replace(/[IL]/g, '1').replace(/O/g, '0');
    const done = this.#db.tx(() => {
      const hit = this.#db.get<{ person: string }>(
        'DELETE FROM codes WHERE hash = ? AND expires_at > ? RETURNING person',
        sha256(code),
        now,
      );
      if (!hit) return null;
      const key = this.#random(32).toString('base64url');
      const device = this.#newId();
      this.#db.run(
        'INSERT INTO devices (id, person, name, key_hash, created_at) VALUES (?, ?, ?, ?, ?)',
        device, hit.person, name, sha256(key), now,
      );
      return { key, device, person: hit.person };
    });
    if (done) return done;
    this.#bad.push(now);
    return 'bad_code';
  }

  devices(person: string | null): DeviceInfo[] {
    return this.#db.all<DeviceInfo>(
      `SELECT id, person, name, created_at AS createdAt FROM devices
       WHERE ?1 IS NULL OR person = ?1 ORDER BY created_at, id`,
      person,
    );
  }

  /** 端末を外す。person を渡すと、その人の端末だけが対象 */
  removeDevice(device: string, person: string | null): boolean {
    return this.#db.tx(() => {
      const n = this.#db.run('DELETE FROM devices WHERE id = ?1 AND (?2 IS NULL OR person = ?2)', device, person);
      if (n === 0) return false;
      this.#db.run('DELETE FROM seen WHERE device = ?', device);
      this.#db.run('DELETE FROM ops WHERE device = ?', device);
      return true;
    });
  }
}

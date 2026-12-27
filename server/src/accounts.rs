//! 人、端末、登録番号

use rusqlite::params;

use crate::crypto::{base64url, hex, sha256};
use crate::db::{Db, Outside, Result};
use crate::json::is_js_space;

pub const CODE_TTL_MS: i64 = 10 * 60 * 1000;
/// 登録番号の打ち間違いを、全体でこの回数まで許す（CODE_TTL_MS ごと）
pub const MAX_BAD_CODES: usize = 20;

/// 見間違えやすい I L O U を除いた 32 文字。8 桁で 40 ビット
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Clone)]
pub struct Caller {
    pub device: String,
    /// 画面の単位。端末にデータを残さない動きではタブごとに違い、残す動きでは device と同じ
    pub screen: String,
    pub person: String,
    pub admin: bool,
}
pub struct Person {
    pub id: String,
    pub name: String,
    pub admin: bool,
}
pub struct Device {
    pub id: String,
    pub person: String,
    pub name: String,
    pub created_at: i64,
}
pub struct Code {
    pub code: String,
    pub expires_at: i64,
}
pub enum Registered {
    Done { key: String, device: String, person: String },
    BadCode,
    Throttled,
}

fn bytes<const N: usize>(outside: &dyn Outside) -> [u8; N] {
    let mut out = [0; N];
    outside.random(&mut out);
    out
}

/// 人と端末の ID。コマンドの引数に使うので「-」で始まらない形にする
fn new_id(outside: &dyn Outside) -> String {
    hex(&bytes::<12>(outside))
}

pub fn authenticate(db: &Db, key: &str) -> Result<Option<Caller>> {
    db.get("SELECT d.id, d.person, p.admin FROM devices d JOIN people p ON p.id = d.person WHERE d.key_hash = ?", [sha256(key)], |r| {
        let device: String = r.get(0)?;
        Ok(Caller { screen: device.clone(), device, person: r.get(1)?, admin: r.get::<_, i64>(2)? == 1 })
    })
}

pub fn add_person(db: &Db, outside: &dyn Outside, name: &str, admin: bool, id: Option<&str>) -> Result<String> {
    let id = id.map_or_else(|| new_id(outside), str::to_owned);
    db.run("INSERT INTO people VALUES (?, ?, ?, ?)", params![id, name, admin, outside.now()])?;
    Ok(id)
}

pub fn people(db: &Db) -> Result<Vec<Person>> {
    db.all("SELECT id, name, admin FROM people ORDER BY created_at, id", [], |r| {
        Ok(Person { id: r.get(0)?, name: r.get(1)?, admin: r.get::<_, i64>(2)? == 1 })
    })
}

/// 番号を発行する。同じ人の前の番号は使えなくなる。知らない人なら None
pub fn issue_code(db: &Db, outside: &dyn Outside, person: &str) -> Result<Option<Code>> {
    // 文字が 32 種類なので、1バイトの余りを取っても偏らない
    let code: String = bytes::<8>(outside).iter().map(|b| char::from(ALPHABET[usize::from(b % 32)])).collect();
    let expires_at = outside.now() + CODE_TTL_MS;
    db.tx(|| {
        if !db.has("SELECT 1 FROM people WHERE id = ?", [person])? {
            return Ok(None);
        }
        db.run("DELETE FROM codes WHERE person = ? OR expires_at <= ?", params![person, outside.now()])?;
        db.run("INSERT INTO codes VALUES (?, ?, ?)", params![sha256(&code), person, expires_at])?;
        Ok(Some(Code { code: format!("{}-{}", &code[..4], &code[4..]), expires_at }))
    })
}

/// 番号の打ち間違いを数えながら、端末を登録する
#[derive(Default)]
pub struct Desk {
    bad: Vec<i64>,
}
impl Desk {
    pub fn register(&mut self, db: &Db, outside: &dyn Outside, code: &str, name: &str) -> Result<Registered> {
        let now = outside.now();
        self.bad.retain(|t| *t > now - CODE_TTL_MS);
        if self.bad.len() >= MAX_BAD_CODES {
            return Ok(Registered::Throttled);
        }
        let code: String = code
            .chars()
            .flat_map(char::to_uppercase)
            .filter(|c| !is_js_space(*c) && *c != '-')
            .map(|c| match c {
                'I' | 'L' => '1',
                'O' => '0',
                c => c,
            })
            .collect();
        let done = db.tx(|| {
            let person: Option<String> =
                db.get("DELETE FROM codes WHERE hash = ? AND expires_at > ? RETURNING person", params![sha256(&code), now], |r| r.get(0))?;
            let Some(person) = person else { return Ok(None) };
            let key = base64url(&bytes::<32>(outside));
            let device = new_id(outside);
            db.run(
                "INSERT INTO devices (id, person, name, key_hash, created_at) VALUES (?, ?, ?, ?, ?)",
                params![device, person, name, sha256(&key), now],
            )?;
            Ok(Some(Registered::Done { key, device, person }))
        })?;
        Ok(done.unwrap_or_else(|| {
            self.bad.push(now);
            Registered::BadCode
        }))
    }
}

pub fn devices(db: &Db, person: Option<&str>) -> Result<Vec<Device>> {
    db.all("SELECT id, person, name, created_at FROM devices WHERE ?1 IS NULL OR person = ?1 ORDER BY created_at, id", [person], |r| {
        Ok(Device { id: r.get(0)?, person: r.get(1)?, name: r.get(2)?, created_at: r.get(3)? })
    })
}

/// 端末を外す。person を渡すと、その人の端末だけが対象
pub fn remove_device(db: &Db, device: &str, person: Option<&str>) -> Result<bool> {
    db.tx(|| {
        if db.run("DELETE FROM devices WHERE id = ?1 AND (?2 IS NULL OR person = ?2)", params![device, person])? == 0 {
            return Ok(false);
        }
        db.run("DELETE FROM seen WHERE device = ?", [device])?;
        db.run("DELETE FROM ops WHERE device = ?", [device])?;
        Ok(true)
    })
}

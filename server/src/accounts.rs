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
    /// 別のサーバーのデータを持って登録した端末か
    pub moved: bool,
}
pub struct Person {
    pub id: String,
    pub name: String,
    pub admin: bool,
    /// まだつないでいない
    pub waiting: bool,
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
    Done {
        key: String,
        device: String,
        person: String,
    },
    BadCode,
    Throttled,
    /// 作り直し用の番号は合っていたが、使えない。番号は使ったことにしない
    Refused(&'static str),
}
/// 端末が、登録のときに言うこと
#[derive(Default)]
pub struct Claim {
    /// 前に登録していたときの、人の ID
    pub person: Option<String>,
    /// これまでに登録したサーバーの目印
    pub servers: Vec<String>,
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
    db.get(
        "SELECT d.id, d.person, p.admin, d.moved FROM devices d JOIN people p ON p.id = d.person WHERE d.key_hash = ?",
        [sha256(key)],
        |r| {
            let device: String = r.get(0)?;
            Ok(Caller { screen: device.clone(), device, person: r.get(1)?, admin: r.get::<_, i64>(2)? == 1, moved: r.get(3)? })
        },
    )
}

pub fn add_person(db: &Db, outside: &dyn Outside, name: &str, admin: bool, id: Option<&str>) -> Result<String> {
    let id = id.map_or_else(|| new_id(outside), str::to_owned);
    // まだつないでいない人なら、その人にする
    if db.run("UPDATE people SET name = ?, admin = ?, waiting = 0 WHERE id = ? AND waiting = 1", params![name, admin, id])? == 0 {
        db.run("INSERT INTO people VALUES (?, ?, ?, ?, 0)", params![id, name, admin, outside.now()])?;
    }
    Ok(id)
}
/// 作り直したサーバーで、家族の端末が持ち主として知っている人を、名前のないまま足す
pub fn expect_person(db: &Db, now: i64, id: &str) -> Result<()> {
    db.run("INSERT OR IGNORE INTO people VALUES (?, '', 0, ?, 1)", params![id, now])?;
    Ok(())
}

pub fn people(db: &Db) -> Result<Vec<Person>> {
    db.all("SELECT id, name, admin, waiting FROM people ORDER BY created_at, id", [], |r| {
        Ok(Person { id: r.get(0)?, name: r.get(1)?, admin: r.get::<_, i64>(2)? == 1, waiting: r.get(3)? })
    })
}

/// 番号を発行する。同じ人の前の番号は使えなくなる。知らない人なら None
pub fn issue_code(db: &Db, outside: &dyn Outside, person: &str) -> Result<Option<Code>> {
    let (code, out) = new_code(outside);
    db.tx(|| {
        if !db.has("SELECT 1 FROM people WHERE id = ? AND waiting = 0", [person])? {
            return Ok(None);
        }
        db.run("DELETE FROM codes WHERE person = ? OR expires_at <= ?", params![person, outside.now()])?;
        db.run("INSERT INTO codes VALUES (?, ?, ?, NULL, NULL)", params![sha256(&code), person, out.expires_at])?;
        Ok(Some(out))
    })
}
/// 作り直し用の番号を発行する。使った端末が覚えている ID で、この名前の人を作る。同じ名前の前の番号は使えなくなる
pub fn issue_rebuild(db: &Db, outside: &dyn Outside, name: &str, admin: bool) -> Result<Code> {
    let (code, out) = new_code(outside);
    db.tx(|| {
        db.run("DELETE FROM codes WHERE (person IS NULL AND name = ?) OR expires_at <= ?", params![name, outside.now()])?;
        db.run("INSERT INTO codes VALUES (?, NULL, ?, ?, ?)", params![sha256(&code), out.expires_at, name, admin])?;
        Ok(out)
    })
}
fn new_code(outside: &dyn Outside) -> (String, Code) {
    // 文字が 32 種類なので、1バイトの余りを取っても偏らない
    let code: String = bytes::<8>(outside).iter().map(|b| char::from(ALPHABET[usize::from(b % 32)])).collect();
    let shown = format!("{}-{}", &code[..4], &code[4..]);
    (code, Code { code: shown, expires_at: outside.now() + CODE_TTL_MS })
}

/// 番号の打ち間違いを数えながら、端末を登録する
#[derive(Default)]
pub struct Desk {
    bad: Vec<i64>,
}
impl Desk {
    /// id は、このサーバーの目印
    pub fn register(&mut self, db: &Db, outside: &dyn Outside, id: &str, code: &str, name: &str, claim: &Claim) -> Result<Registered> {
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
            let hash = sha256(&code);
            let found = db.get("SELECT person, name, admin FROM codes WHERE hash = ? AND expires_at > ?", params![hash, now], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<bool>>(2)?))
            })?;
            let person = match found {
                None => return Ok(None),
                Some((Some(person), ..)) => person,
                Some((None, name, admin)) => {
                    let Some(person) = &claim.person else { return Ok(Some(Registered::Refused("no_person"))) };
                    if db.has("SELECT 1 FROM people WHERE id = ? AND waiting = 0", [person])? {
                        return Ok(Some(Registered::Refused("person_exists")));
                    }
                    add_person(db, outside, &name.unwrap_or_default(), admin.unwrap_or_default(), Some(person))?
                }
            };
            db.run("DELETE FROM codes WHERE hash = ?", [&hash])?;
            let moved = claim.servers.iter().any(|s| s != id);
            let key = base64url(&bytes::<32>(outside));
            let device = new_id(outside);
            db.run(
                "INSERT INTO devices (id, person, name, key_hash, created_at, moved) VALUES (?, ?, ?, ?, ?, ?)",
                params![device, person, name, sha256(&key), now, moved],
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

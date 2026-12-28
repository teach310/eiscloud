//! 人、端末、登録番号

use std::collections::BTreeSet;

use rusqlite::params;

use crate::crypto::{base64url, hex, person_id, same, sha256};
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
        secret: String,
    },
    BadCode,
    Throttled,
    /// 番号は合っていたが、つなげない。wrong_person のほかは、番号は使ったことにしない
    Refused(&'static str),
}
/// 端末が、登録のときに言うこと
#[derive(Default)]
pub struct Claim {
    /// 前に登録していたときの、人の ID
    pub person: Option<String>,
    /// そのときに受け取った、人の秘密
    pub secret: Option<String>,
    /// これまでに登録したサーバーの目印
    pub servers: Vec<String>,
}

fn bytes<const N: usize>(outside: &dyn Outside) -> [u8; N] {
    let mut out = [0; N];
    outside.random(&mut out);
    out
}

/// 端末の ID。コマンドの引数に使うので「-」で始まらない形にする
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

fn new_secret(outside: &dyn Outside) -> String {
    base64url(&bytes::<32>(outside))
}

/// id を渡すのは、端末を全部なくした人を引き継ぐとき。もういる人の ID なら None
pub fn add_person(db: &Db, outside: &dyn Outside, name: &str, admin: bool, id: Option<&str>) -> Result<Option<String>> {
    let Some(id) = id else {
        let secret = new_secret(outside);
        let id = person_id(&secret);
        insert_person(db, outside.now(), &id, name, admin, Some(&secret))?;
        return Ok(Some(id));
    };
    db.tx(|| {
        take_over(db)?;
        Ok(insert_person(db, outside.now(), id, name, admin, None)?.then(|| id.to_owned()))
    })
}
/// もういる人なら false。まだつないでいない人なら、その人にする
fn insert_person(db: &Db, now: i64, id: &str, name: &str, admin: bool, secret: Option<&str>) -> Result<bool> {
    let done = db.run(
        "INSERT INTO people VALUES (?, ?, ?, ?, 0, ?) ON CONFLICT (id) DO UPDATE
           SET name = excluded.name, admin = excluded.admin, waiting = 0, secret = excluded.secret WHERE waiting = 1",
        params![id, name, admin, now, secret],
    )?;
    Ok(done > 0)
}
/// --id で足したのを、取り消す。まだどの端末もつないでいない人だけ。発行してある番号も使えなくする
pub fn cancel_person(db: &Db, id: &str) -> Result<bool> {
    db.tx(|| {
        // 秘密は、はじめの端末がつなぐときに決まる
        if db.run("UPDATE people SET name = '', admin = 0, waiting = 1 WHERE id = ? AND waiting = 0 AND secret IS NULL", [id])? == 0 {
            return Ok(false);
        }
        db.run("DELETE FROM codes WHERE person = ?", [id])?;
        // 家族の端末から届いたまとまりがあれば、持ち主として残す
        db.run("DELETE FROM people WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM groups WHERE owner = ?1)", [id])?;
        Ok(true)
    })
}
/// ほかのサーバーのデータを持つ端末を受け入れるサーバーになった。作り直しを始めたときと、控えから戻したときに呼ぶ
pub fn take_over(db: &Db) -> Result<()> {
    db.run("INSERT OR IGNORE INTO meta VALUES ('moved', 1)", [])?;
    Ok(())
}
/// 作り直したサーバーで、家族の端末が持ち主として知っている人を、名前のないまま足す
pub fn expect_person(db: &Db, now: i64, id: &str) -> Result<()> {
    db.run("INSERT OR IGNORE INTO people VALUES (?, '', 0, ?, 1, NULL)", params![id, now])?;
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
        take_over(db)?;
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
            let refused = |why| Ok(Some(Registered::Refused(why)));
            let (person, secret) = match found {
                None => return Ok(None),
                Some((Some(person), ..)) => {
                    let claimed = claim.secret.clone().filter(|_| claim.person.as_ref() == Some(&person));
                    let kept: Option<String> = db.get("SELECT secret FROM people WHERE id = ?", [&person], |r| r.get(0))?.flatten();
                    let secret = match kept {
                        // 同じ ID を、秘密の違う端末が引き継いでいる。合流させると、この端末の「自分だけ」が、その端末に渡る
                        Some(kept) if claim.person.as_ref() == Some(&person) && !claimed.as_ref().is_some_and(|s| same(s, &kept)) => {
                            return refused("person_taken");
                        }
                        Some(kept) => kept,
                        // --id で足した人のはじめの端末が、ID と合う秘密を持っている。引き継ぐ人ではなく、本人である。
                        // つなぐと、引き継ぐ人に出し直した番号で、本人の「自分だけ」が見える。管理する人に決めてもらう
                        None if claimed.as_ref().is_some_and(|s| same(&person_id(s), &person)) => return refused("person_taken"),
                        // 引き継ぐ人が、別の人のデータの残る端末に入れた。端末の側でも断るが、秘密を決めてからでは、だれもつないで
                        // いないのに取り消せなくなる。番号を渡す相手か端末を間違えているので、番号は使えなくする
                        None if claim.person.as_ref().is_some_and(|p| *p != person) => {
                            db.run("DELETE FROM codes WHERE hash = ?", [&hash])?;
                            return refused("wrong_person");
                        }
                        // 前に --id で引き継いだ人なら、そのときの秘密を持っている。それをこの人の秘密にする
                        None => {
                            let secret = claimed.unwrap_or_else(|| new_secret(outside));
                            db.run("UPDATE people SET secret = ? WHERE id = ?", [&secret, &person])?;
                            secret
                        }
                    };
                    (person, secret)
                }
                Some((None, name, admin)) => {
                    // 人の ID は、家族なら知っている。秘密と合うときだけ、本人とみなす
                    let (Some(person), Some(secret)) = (&claim.person, &claim.secret) else { return refused("no_person") };
                    if !same(&person_id(secret), person) {
                        return refused("no_person");
                    }
                    if !insert_person(db, now, person, &name.unwrap_or_default(), admin.unwrap_or_default(), Some(secret))? {
                        return refused("person_exists");
                    }
                    (person.clone(), secret.clone())
                }
            };
            db.run("DELETE FROM codes WHERE hash = ?", [&hash])?;
            let known = claim.person.as_ref() == Some(&person) && claim.secret.as_ref().is_some_and(|s| same(s, &secret));
            let moved = known && claim.servers.iter().any(|s| s != id) && db.has("SELECT 1 FROM meta WHERE key = 'moved'", [])?;
            let key = base64url(&bytes::<32>(outside));
            let device = new_id(outside);
            db.run(
                "INSERT INTO devices (id, person, name, key_hash, created_at, moved) VALUES (?, ?, ?, ?, ?, ?)",
                params![device, person, name, sha256(&key), now, moved],
            )?;
            Ok(Some(Registered::Done { key, device, person, secret }))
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

/// このうち、もう外されている端末
pub fn removed(db: &Db, mut devices: BTreeSet<String>) -> Result<BTreeSet<String>> {
    for id in db.all("SELECT id FROM devices", [], |r| r.get::<_, String>(0))? {
        devices.remove(&id);
    }
    Ok(devices)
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

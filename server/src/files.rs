//! ファイルの部屋の記録。中身は disk.rs が置く。決まりは docs/design.md の「ファイル」にある
//!
//! ここにあるのは、データベースのスレッドで動く分だけ。ディスクの読み書きは、呼ぶ側（http.rs）が間にはさむ。

use std::fmt::Write;
use std::path::PathBuf;

use rusqlite::{Row, params};
use sha2::{Digest, Sha256};

use crate::accounts::Caller;
use crate::crypto::hex;
use crate::db::{Db, Error, Outside, Result};
use crate::disk::{Disk, Listing};
use crate::protocol::{KEEP_MS, MAX_SAFE, PART_BYTES, UPLOAD_KEEP_MS, WAIT_MS, owner_of};
use crate::room::{group, next};

pub struct Files {
    pub dir: PathBuf,
    /// 全部で、ここまで預かる
    pub limit: i64,
    /// ディスクの空きが、これより少なくなるなら預からない
    pub min_free: i64,
    /// 1つの部分の大きさ。ふだんは PART_BYTES で、試験のときだけ小さくする
    pub part: i64,
}
impl Files {
    pub fn new(dir: PathBuf, limit: i64, min_free: i64) -> Files {
        Files { dir, limit, min_free, part: PART_BYTES }
    }
}

/// 1つの版が使うファイル1つ
#[derive(Clone)]
pub struct Use {
    pub id: String,
    pub size: i64,
    pub hash: String,
    /// files の n。中身がサーバーになければ None
    pub file: Option<i64>,
}

struct Upload {
    n: i64,
    size: i64,
    hash: Option<String>,
    name: String,
    done: bool,
}
impl Upload {
    fn read(r: &Row<'_>) -> rusqlite::Result<Upload> {
        Ok(Upload { n: r.get(0)?, size: r.get(1)?, hash: r.get(2)?, name: r.get(3)?, done: r.get(4)? })
    }
}

/// 送るファイルを指す、まとまりと ID
#[derive(Clone)]
pub struct Key {
    pub group: String,
    pub id: String,
}

pub enum Begin {
    /// もう預かっている
    Done,
    /// 送る。have は、もう届いている部分の番号（はじめ、終わりの次）
    Send {
        have: Vec<(i64, i64)>,
    },
    /// 尋ねられただけで、待っている版がないので、始めない
    Unwanted,
    NotFound,
    /// 前に始めたときと、大きさや中身が違う
    Differs,
    Full,
}
pub enum Start {
    /// もう届いている
    Have,
    Write {
        n: i64,
        name: String,
        offset: i64,
    },
    NotFound,
    Differs,
    Full,
}
pub enum Finish {
    Done,
    Move(Plan),
    NotFound,
    /// まだ届いていない部分がある
    Incomplete,
    Differs,
    /// 同じ名前の古いものを消している途中
    Busy,
}
/// 送りかけを、預かったものにする
#[derive(Clone)]
pub struct Plan {
    n: i64,
    pub from: String,
    pub to: String,
    pub size: i64,
    hash: String,
    key: Key,
}
pub struct Found {
    pub name: String,
    pub size: i64,
}

/// ディスクの上の名前。元の名前や持ち主は分からない。
/// 控えから戻して記録がなくなっても、「この人が、このまとまりに送った、この中身」と言えるものだけが、同じ名前を作れる
fn whole_name(key: &Key, person: &str, size: i64, hash: &str) -> String {
    let mut out = hex(&Sha256::digest(format!("{}\n{person}\n{}\n{size}\n{hash}", key.group, key.id)));
    out.truncate(32);
    out
}
/// 部分ごとのハッシュを並べたもののハッシュ
fn root<'a>(parts: impl Iterator<Item = &'a String>) -> String {
    let mut all = Sha256::new();
    parts.for_each(|p| all.update(p));
    hex(&all.finalize())
}

/// 版 u が見えるか。まとまりが見えることは、先に確認しておく。?1 は、持ち主でなければ 1。?2 は、履歴の期限
const SEEN: &str = "(EXISTS (SELECT 1 FROM items i WHERE i.group_id = u.group_id AND i.id = u.item AND i.ver = u.ver AND i.deleted = 0)
   OR EXISTS (SELECT 1 FROM versions v WHERE v.group_id = u.group_id AND v.id = u.item AND v.ver = u.ver AND v.fam >= ?1 AND v.kept_at > ?2))";

/// 1つの処理の間だけ使う、部品の組
pub struct Desk<'a> {
    pub files: &'a Files,
    pub db: &'a Db,
    pub outside: &'a dyn Outside,
}

impl Desk<'_> {
    fn mine(&self, me: &Caller, key: &Key) -> Result<Option<Upload>> {
        self.db.get(
            "SELECT n, size, hash, name, done FROM files WHERE group_id = ? AND id = ? AND person = ?",
            [&key.group, &key.id, &me.person],
            Upload::read,
        )
    }
    /// 使っている量。送りかけは、申告された大きさで数える
    pub fn used(&self) -> Result<i64> {
        let sum = |sql| self.db.get(sql, [], |r| r.get::<_, i64>(0)).map(Option::unwrap_or_default);
        Ok(sum("SELECT coalesce(sum(size), 0) FROM files")? + sum("SELECT coalesce(sum(size), 0) FROM strays")?)
    }
    /// ディスクに、あと size バイト置いても、決めた空きが残るか。送りかけの、まだ届いていない分も引いておく
    fn fits(&self, size: i64) -> Result<bool> {
        let coming: i64 = self
            .db
            .get(
                "SELECT coalesce(sum(max(size - ?1 * (SELECT count(*) FROM parts WHERE file = n), 0)), 0) FROM files WHERE done = 0",
                [self.files.part],
                |r| r.get(0),
            )?
            .unwrap_or_default();
        Ok(self.outside.free(&self.files.dir).saturating_sub(coming).saturating_sub(size) >= self.files.min_free)
    }

    /// 送り始める。または、どこまで届いているかを尋ねる。
    /// lost は、控えから戻して失われた時点の印を、端末が持っているか。
    /// 持っていれば、見えないまとまりにも送れる。中身を持つのが、もう見えなくなった家族の端末だけかもしれないため。
    /// そのまとまりがあるか、ファイルが要るかは教えず、いつも同じように受け取る
    pub fn begin(&self, me: &Caller, key: &Key, size: i64, hash: Option<&str>, lost: bool, ask: bool) -> Result<Begin> {
        let owner = owner_of(&key.group);
        let g = group(self.db, &key.group)?.filter(|g| g.visible_to(&me.person));
        let known = owner == me.person || g.is_some();
        let allowed = known || (lost && self.db.has("SELECT 1 FROM people WHERE id = ?", [owner])?);
        if !allowed {
            return Ok(Begin::NotFound);
        }
        let differs = |u: &Upload| u.size != size || matches!((&u.hash, hash), (Some(a), Some(b)) if a != b);
        let mine = self.mine(me, key)?;
        if mine.as_ref().is_some_and(differs) {
            return Ok(Begin::Differs);
        }
        if mine.as_ref().is_some_and(|u| u.done) {
            return Ok(Begin::Done);
        }
        if let Some(hash) = hash
            && (self.visible(me, key, Some(hash))?.is_some_and(|u| u.size == size) || self.adopt(key, &me.person, size, hash)?.is_some())
        {
            return Ok(Begin::Done);
        }
        if let Some(u) = mine {
            let parts: Vec<i64> = self.db.all("SELECT part FROM parts WHERE file = ? ORDER BY part", [u.n], |r| r.get(0))?;
            let mut have: Vec<(i64, i64)> = Vec::new();
            for p in parts {
                match have.last_mut() {
                    Some((_, end)) if *end == p => *end += 1,
                    _ => have.push((p, p + 1)),
                }
            }
            return Ok(Begin::Send { have });
        }
        // 見えるまとまりでだけ答える。見えないまとまりでは、要るかどうかを教えず、いつも受け取る
        if ask && known && !self.visible_missing(me, key)?.is_some_and(|u| u.size == size && Some(u.hash.as_str()) == hash) {
            return Ok(Begin::Unwanted);
        }
        // 足し算があふれないように、先に1つの大きさを見る
        if size > self.files.limit || self.used()? > self.files.limit - size || !self.fits(size)? {
            return Ok(Begin::Full);
        }
        let mut name = [0; 16];
        self.outside.random(&mut name);
        self.db.run(
            "INSERT INTO files (group_id, id, person, size, hash, name, done, at) VALUES (?, ?, ?, ?, NULL, ?, 0, ?)",
            params![key.group, key.id, me.person, size, hex(&name), self.outside.now()],
        )?;
        Ok(Begin::Send { have: Vec::new() })
    }

    /// 1つの部分を書く場所。始めたことのない人には、まとまりがあるかどうかも教えない
    pub fn start(&self, me: &Caller, key: &Key, part: i64, len: i64, hash: &str) -> Result<Start> {
        let Some(u) = self.mine(me, key)? else { return Ok(Start::NotFound) };
        let offset = part.saturating_mul(self.files.part);
        if part < 0 || offset >= u.size || len != self.files.part.min(u.size - offset) {
            return Ok(Start::Differs);
        }
        if u.done {
            return Ok(Start::Have);
        }
        let known: Option<String> = self.db.get("SELECT hash FROM parts WHERE file = ? AND part = ?", [u.n, part], |r| r.get(0))?;
        if let Some(known) = known {
            return Ok(if known == hash { Start::Have } else { Start::Differs });
        }
        // ほかのものがディスクを使ったかもしれないので、書く前にも見る
        if !self.fits(0)? {
            return Ok(Start::Full);
        }
        Ok(Start::Write { n: u.n, name: u.name, offset })
    }
    /// ディスクに書き切ったあとに呼ぶ。待つ間に取りやめていたら false
    pub fn wrote(&self, n: i64, part: i64, hash: &str) -> Result<bool> {
        if self.db.run("UPDATE files SET at = ? WHERE n = ? AND done = 0", [self.outside.now(), n])? == 0 {
            return Ok(false);
        }
        self.db.run("INSERT OR IGNORE INTO parts VALUES (?, ?, ?)", params![n, part, hash])?;
        Ok(true)
    }

    pub fn finish(&self, me: &Caller, key: &Key, hash: &str) -> Result<Finish> {
        let Some(u) = self.mine(me, key)? else { return Ok(Finish::NotFound) };
        if u.done {
            return Ok(if u.hash.as_deref() == Some(hash) { Finish::Done } else { Finish::Differs });
        }
        let parts: Vec<String> = self.db.all("SELECT hash FROM parts WHERE file = ? ORDER BY part", [u.n], |r| r.get(0))?;
        if i64::try_from(parts.len()) != Ok((u.size + self.files.part - 1) / self.files.part) {
            return Ok(Finish::Incomplete);
        }
        if root(parts.iter()) != hash {
            return Ok(Finish::Differs);
        }
        if self.adopt(key, &me.person, u.size, hash)?.is_some() {
            return Ok(Finish::Done);
        }
        let to = whole_name(key, &me.person, u.size, hash);
        if self.db.has("SELECT 1 FROM strays WHERE name = ? AND due > 0", [&to])? {
            return Ok(Finish::Busy);
        }
        Ok(Finish::Move(Plan { n: u.n, from: u.name, to, size: u.size, hash: hash.into(), key: key.clone() }))
    }
    /// 名前を変え、ディスクへ書き切ったあとに呼ぶ。ここで初めて「預かった」になる
    pub fn finished(&self, plan: &Plan) -> Result<bool> {
        let Plan { n, to, size, hash, key, .. } = plan;
        let now = self.outside.now();
        self.db.run("DELETE FROM strays WHERE name = ?", [to])?;
        let changed =
            self.db.run("UPDATE files SET done = 1, hash = ?, name = ?, at = ? WHERE n = ? AND done = 0", params![hash, to, now, n])?;
        if changed == 0 {
            // 同時に2回終わらせたか、待つ間に取りやめた。取りやめたのなら、中身は残っている
            if self.db.has("SELECT 1 FROM files WHERE name = ?", [to])? {
                return Ok(true);
            }
            self.db.run("INSERT INTO strays VALUES (?, 1, ?, ?, 0)", params![to, size, now + KEEP_MS])?;
            return Ok(false);
        }
        self.db.run("DELETE FROM parts WHERE file = ?", [n])?;
        self.link(*n, key, *size, hash)?;
        Ok(true)
    }
    /// 送りかけを取りやめる。預かったあとなら、何もしない
    pub fn cancel(&self, me: &Caller, key: &Key) -> Result<()> {
        if let Some(u) = self.mine(me, key)?.filter(|u| !u.done) {
            self.drop_upload(u.n)?;
        }
        Ok(())
    }
    fn drop_upload(&self, n: i64) -> Result<()> {
        self.db.run("DELETE FROM parts WHERE file = ?", [n])?;
        self.db.run("INSERT OR REPLACE INTO strays SELECT name, done, size, ?, 1 FROM files WHERE n = ?", [self.outside.now(), n])?;
        self.db.run("DELETE FROM files WHERE n = ?", [n])?;
        Ok(())
    }

    // ---- 見えるもの、使えるもの ----

    /// その人に見える版が使っている、預かったファイル
    fn visible(&self, me: &Caller, key: &Key, hash: Option<&str>) -> Result<Option<Upload>> {
        let Some(g) = group(self.db, &key.group)?.filter(|g| g.visible_to(&me.person)) else { return Ok(None) };
        self.db.get(
            &format!(
                "SELECT f.n, f.size, f.hash, f.name, f.done FROM files f
                 WHERE f.group_id = ?3 AND f.id = ?4 AND f.done = 1 AND (?5 IS NULL OR f.hash = ?5)
                   AND EXISTS (SELECT 1 FROM uses u WHERE u.file = f.n AND {SEEN}) ORDER BY f.n LIMIT 1"
            ),
            params![g.owner != me.person, self.outside.now() - KEEP_MS, key.group, key.id, hash],
            Upload::read,
        )
    }
    pub fn read(&self, me: &Caller, key: &Key, hash: &str) -> Result<Option<Found>> {
        Ok(self.visible(me, key, Some(hash))?.map(|u| Found { name: u.name, size: u.size }))
    }
    /// 変更（put）が使うファイルを引く。使えないものが1つでもあれば None。
    /// 使えるのは、自分が送り終えたものと、自分に見える版が使っているもの。
    /// 見える版が使っているのに中身がないものも、そのまま引き継げる。中身がない件の名前を直せなくならないように
    pub fn usable(&self, me: &Caller, group_id: &str, ids: &[String]) -> Result<Option<Vec<Use>>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let key = Key { group: group_id.into(), id: id.clone() };
            let found = match self.mine(me, &key)?.filter(|u| u.done) {
                Some(u) => Some(u),
                None => self.visible(me, &key, None)?,
            };
            let next = match found {
                Some(Upload { n, size, hash: Some(hash), .. }) => Some(Use { id: id.clone(), size, hash, file: Some(n) }),
                _ => self.visible_missing(me, &key)?,
            };
            let Some(next) = next else { return Ok(None) };
            out.push(next);
        }
        Ok(Some(out))
    }
    fn visible_missing(&self, me: &Caller, key: &Key) -> Result<Option<Use>> {
        let Some(g) = group(self.db, &key.group)?.filter(|g| g.visible_to(&me.person)) else { return Ok(None) };
        self.db.get(
            &format!("SELECT u.size, u.hash FROM uses u WHERE u.group_id = ?3 AND u.id = ?4 AND u.file IS NULL AND {SEEN} LIMIT 1"),
            params![g.owner != me.person, self.outside.now() - KEEP_MS, key.group, key.id],
            |r| Ok(Use { id: key.id.clone(), size: r.get(0)?, hash: r.get(1)?, file: None }),
        )
    }

    /// 控えから戻したあとに送り直された版が、使っていたファイルを引く。ハッシュまで言えるのは、その版を見たことのある人だけ
    pub fn recall(&self, key: &Key, size: i64, hash: &str) -> Result<Option<i64>> {
        let kept = self.db.get(
            "SELECT n FROM files WHERE group_id = ? AND id = ? AND size = ? AND hash = ? AND done = 1 ORDER BY n LIMIT 1",
            params![key.group, key.id, size, hash],
            |r| r.get(0),
        )?;
        if kept.is_some() || !self.db.has("SELECT 1 FROM strays WHERE whole = 1 AND due = 0", [])? {
            return Ok(kept);
        }
        for person in self.db.all("SELECT id FROM people ORDER BY created_at, id", [], |r| r.get::<_, String>(0))? {
            if let Some(n) = self.adopt(key, &person, size, hash)? {
                return Ok(Some(n));
            }
        }
        Ok(None)
    }
    /// ディスクにだけ残っていた、その人が送ったファイルを、記録に戻す。使う件より先に、ファイルだけを尋ねられることもあるので、
    /// どの版も使わないままでも、待っていたときの期限までは残るようにする
    fn adopt(&self, key: &Key, person: &str, size: i64, hash: &str) -> Result<Option<i64>> {
        let name = whole_name(key, person, size, hash);
        let old: Option<(i64, bool)> =
            self.db.get("SELECT n, done FROM files WHERE group_id = ? AND id = ? AND person = ?", [&key.group, &key.id, person], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        // 同じ ID で、違う中身をもう預かっている。いま使われているほうを残す
        if old.is_some_and(|(_, done)| done) {
            return Ok(None);
        }
        let till: Option<i64> = self.db.get(
            "DELETE FROM strays WHERE name = ? AND whole = 1 AND size = ? AND due = 0 RETURNING till",
            params![name, size],
            |r| r.get(0),
        )?;
        let Some(till) = till else { return Ok(None) };
        // 途中まで送り直していた分は、もう要らない
        if let Some((old, _)) = old {
            self.drop_upload(old)?;
        }
        let n = self
            .db
            .get(
                "INSERT INTO files (group_id, id, person, size, hash, name, done, at) VALUES (?, ?, ?, ?, ?, ?, 1, ?) RETURNING n",
                params![key.group, key.id, person, size, hash, name, self.outside.now().max(till - KEEP_MS)],
                |r| r.get(0),
            )?
            .ok_or(Error::Version)?;
        self.link(n, key, size, hash)?;
        Ok(Some(n))
    }
    /// 届いたファイルを、中身がないままだった版につなぐ。端末に伝わるように、件の番号を進める
    fn link(&self, n: i64, key: &Key, size: i64, hash: &str) -> Result<()> {
        let to = params![key.group, key.id, size, hash];
        let items: Vec<(String, String)> = self.db.all(
            "SELECT item, ver FROM uses WHERE group_id = ? AND id = ? AND size = ? AND hash = ? AND file IS NULL ORDER BY item, ver",
            to,
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for (item, ver) in items {
            self.db.run(
                "UPDATE uses SET file = ? WHERE group_id = ? AND item = ? AND ver = ? AND id = ? AND size = ? AND hash = ? AND file IS NULL",
                params![n, key.group, item, ver, key.id, size, hash],
            )?;
            self.touch(&key.group, &item, &ver)?;
        }
        Ok(())
    }
    fn touch(&self, group: &str, item: &str, ver: &str) -> Result<()> {
        let live = "SELECT 1 FROM items WHERE group_id = ? AND id = ? AND ver = ? AND deleted = 0";
        if self.db.has(live, [group, item, ver])? {
            self.db.run("UPDATE items SET seq = ? WHERE group_id = ? AND id = ?", params![next(self.db)?, group, item])?;
        }
        Ok(())
    }

    // ---- 片づけ ----

    /// 起動のときに、記録とディスクを突き合わせる。控えから戻すと、どちらか片方にしかないものができる
    pub fn reconcile(&self, disk: &Listing) -> Result<()> {
        self.db.tx(|| {
            let now = self.outside.now();
            for (name, whole, size) in self.db.all("SELECT name, whole, size FROM strays", [], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, i64>(2)?))
            })? {
                let there = if whole { &disk.wholes } else { &disk.parts }.get(&name);
                if there != Some(&size) {
                    self.db.run("DELETE FROM strays WHERE name = ?", [name])?;
                }
            }
            // 「すぐ消す」の途中だったものも、少し前のデータベースに戻ったのなら、そのあとで使われていたかもしれない
            self.db.run("UPDATE strays SET due = 0, till = max(till, ?) WHERE due > 0 AND whole = 1", [now + KEEP_MS])?;
            for (n, name, size, done) in self.db.all("SELECT n, name, size, done FROM files", [], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, bool>(3)?))
            })? {
                if !done {
                    if !disk.parts.contains_key(&name) {
                        self.db.run("DELETE FROM parts WHERE file = ?", [n])?;
                    }
                } else if disk.wholes.get(&name) != Some(&size) {
                    let used = self.db.all("SELECT group_id, item, ver FROM uses WHERE file = ? ORDER BY group_id, item", [n], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                    })?;
                    self.db.run("UPDATE uses SET file = NULL WHERE file = ?", [n])?;
                    self.db.run("DELETE FROM files WHERE n = ?", [n])?;
                    for (group, item, ver) in used {
                        self.touch(&group, &item, &ver)?;
                    }
                }
            }
            let known = |name: &str| {
                Ok::<_, Error>(
                    self.db.has("SELECT 1 FROM files WHERE name = ?", [name])?
                        || self.db.has("SELECT 1 FROM strays WHERE name = ?", [name])?,
                )
            };
            for (list, whole) in [(&disk.parts, false), (&disk.wholes, true)] {
                for (name, size) in list {
                    if !known(name)? {
                        // 記録のない送りかけは、続きを送れないので消す
                        self.db.run("INSERT INTO strays VALUES (?, ?, ?, ?, ?)", params![name, whole, size, now + WAIT_MS, !whole])?;
                    }
                }
            }
            self.db.run("DELETE FROM meta WHERE key = 'uncounted'", [])?;
            // 置き場所を間違えて起動したあとなどに、正しい場所で起動し直したら、元に戻す
            for (group, id, size, hash) in self.db.all(
                "SELECT DISTINCT group_id, id, size, hash FROM uses WHERE file IS NULL ORDER BY group_id, id, size, hash",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?)),
            )? {
                self.recall(&Key { group, id }, size, &hash)?;
            }
            Ok(())
        })
    }

    /// 期限の過ぎたものを「すぐ消す」にする。版の片づけと同じトランザクションの中で、版より前に呼ぶ
    pub fn sweep(&self) -> Result<()> {
        let now = self.outside.now();
        let old = "SELECT v.group_id, v.id, v.ver FROM versions v WHERE v.kept_at <= ?";
        self.db.run(
            &format!(
                "UPDATE files SET at = ?2 WHERE n IN (SELECT file FROM uses WHERE (group_id, item, ver) IN ({}))",
                old.replace('?', "?1")
            ),
            [now - KEEP_MS, now],
        )?;
        self.db.run(&format!("DELETE FROM uses WHERE (group_id, item, ver) IN ({old})"), [now - KEEP_MS])?;
        for n in self.db.all(
            "SELECT n FROM files WHERE (done = 0 AND at <= ?) OR (done = 1 AND at <= ? AND NOT EXISTS (SELECT 1 FROM uses WHERE file = n))",
            [now - UPLOAD_KEEP_MS, now - KEEP_MS],
            |r| r.get(0),
        )? {
            self.drop_upload(n)?;
        }
        self.db.run("UPDATE strays SET due = 1 WHERE due = 0 AND till <= ?", [now])?;
        Ok(())
    }
    /// `waiting drop` が、消している途中のものがあるか
    pub fn dropping(&self) -> Result<bool> {
        self.db.has("SELECT 1 FROM strays WHERE due = 2", [])
    }
    /// `waiting drop` が途中で止まっていたら、続きは、サーバーの片づけでする。もう動いていないことは、呼ぶ側が disk::alone_now で見る
    pub fn take_over(&self) -> Result<()> {
        self.db.run("UPDATE strays SET due = 1 WHERE due = 2", []).map(drop)
    }
    /// すぐ消してよいものがあるか。待っていたファイルを記録に戻すと、同じファイルの送りかけが要らなくなる。
    /// 次の片づけまで置くと、もうないものを、使っている量に数え続ける
    pub fn has_due(&self) -> Result<bool> {
        self.db.has("SELECT 1 FROM strays WHERE due = 1", [])
    }
    /// いますぐディスクから消すもの。消したら removed に渡す
    pub fn due(&self) -> Result<Vec<(bool, String)>> {
        self.db.all("SELECT whole, name FROM strays WHERE due = 1 ORDER BY name", [], |r| Ok((r.get(0)?, r.get(1)?)))
    }
    /// kept は、ディスクの上の「最後に使われた時」が新しかったので、消さなかったもの
    pub fn removed(&self, names: &[String], kept: &[(String, i64)]) -> Result<()> {
        self.db.tx(|| {
            for name in names {
                self.db.run("DELETE FROM strays WHERE name = ? AND due = 1", [name])?;
            }
            for (name, at) in kept {
                self.db.run("UPDATE strays SET due = 0, till = ? WHERE name = ? AND due = 1", params![at + KEEP_MS, name])?;
            }
            Ok(())
        })
    }
}

/// 控えから戻したあと、使う件を待っているファイル
pub struct Waiting {
    pub files: i64,
    pub bytes: i64,
    /// 一番早い期限
    pub until: Option<i64>,
}
/// 控えから戻したあと、まだ起動していないか。記録のないファイルは起動のときに数えるので、それまでは、待っているものが分からない
pub fn uncounted(db: &Db) -> Result<bool> {
    db.has("SELECT 1 FROM meta WHERE key = 'uncounted'", [])
}
/// 先に尋ねられて記録に戻ったのに、まだどの版も使っていないもの。ふつうの、使われていないファイルより長く残るもの（at が先）だけ。
/// 送り終えたばかりのファイルの at は、いまより先にならない。?1 は、いまの時刻
const ADOPTED: &str = "done = 1 AND at > ?1 AND NOT EXISTS (SELECT 1 FROM uses WHERE file = n)";
pub fn waiting(db: &Db, now: i64) -> Result<Waiting> {
    let sql = format!(
        "SELECT count(*), coalesce(sum(size), 0), min(till) FROM (
           SELECT size, till FROM strays WHERE whole = 1 AND due = 0
           UNION ALL SELECT size, at + ?2 FROM files WHERE {ADOPTED})"
    );
    let row = db.get(&sql, [now, KEEP_MS], |r| Ok(Waiting { files: r.get(0)?, bytes: r.get(1)?, until: r.get(2)? }))?;
    Ok(row.unwrap_or(Waiting { files: 0, bytes: 0, until: None }))
}
/// 待っているファイルを、期限より前に、人が決めて消す。サーバーが動いていてもよい。返すのは、消した数と量。
/// 起動の突き合わせとは重ならないように、呼ぶ側が disk::alone で順番を取っておく。
/// 1つずつ、端末にもサーバーの片づけにも取られない形（due = 2）にしてから消すので、途中で止まっても、消したものを「ある」とは言わない
pub fn drop_waiting(db: &Db, disk: &Disk, now: i64) -> Result<(i64, i64)> {
    let (mut files, mut bytes) = (0, 0);
    // 先に見てから消すまでの間に、使う件が見つかることも、尋ねられて記録に戻ることもある。1つずつ、消す前にもう一度見る
    let sql = format!(
        "SELECT name, size FROM strays WHERE whole = 1 AND due = 0 UNION ALL SELECT name, size FROM files WHERE {ADOPTED} ORDER BY name"
    );
    for (name, size) in db.all(&sql, [now], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let taken = db.tx(|| {
            if db.run("UPDATE strays SET due = 2 WHERE name = ? AND due = 0", [&name])? > 0 {
                return Ok(true);
            }
            let to = params![now, name];
            db.run(&format!("INSERT OR REPLACE INTO strays SELECT name, 1, size, ?1, 2 FROM files WHERE name = ?2 AND {ADOPTED}"), to)?;
            Ok(db.run(&format!("DELETE FROM files WHERE name = ?2 AND {ADOPTED}"), to)? > 0)
        })?;
        if !taken {
            continue;
        }
        disk.remove(true, &name)?;
        db.run("DELETE FROM strays WHERE name = ? AND due = 2", [&name])?;
        files += 1;
        bytes += size;
    }
    Ok((files, bytes))
}

/// 件や版の返事に足す `,"files":[…]`。使っていなければ、何も足さない
pub fn write_uses(db: &Db, count: i64, at: (&str, &str, &str), out: &mut String) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    let uses = db.all(
        "SELECT id, size, hash, file FROM uses WHERE group_id = ? AND item = ? AND ver = ? ORDER BY pos",
        [at.0, at.1, at.2],
        |r| Ok(Use { id: r.get(0)?, size: r.get(1)?, hash: r.get(2)?, file: r.get(3)? }),
    )?;
    out.push_str(r#","files":["#);
    for (n, Use { id, size, hash, file }) in uses.iter().enumerate() {
        let comma = if n > 0 { "," } else { "" };
        let _ = write!(out, r#"{comma}{{"id":"{id}","size":{size},"hash":"{hash}","missing":{}}}"#, file.is_none());
    }
    out.push(']');
    Ok(())
}
pub fn save_uses(db: &Db, at: (&str, &str, &str), uses: &[Use]) -> Result<()> {
    db.run("DELETE FROM uses WHERE group_id = ? AND item = ? AND ver = ?", [at.0, at.1, at.2])?;
    for (pos, u) in uses.iter().enumerate() {
        let pos = i64::try_from(pos).unwrap_or(MAX_SAFE);
        db.run("INSERT INTO uses VALUES (?, ?, ?, ?, ?, ?, ?, ?)", params![at.0, at.1, at.2, pos, u.id, u.size, u.hash, u.file])?;
    }
    Ok(())
}

//! データの部屋。1件ずつ預かり、変わった分だけ配る。決まりは docs/design.md にある

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use rusqlite::{Row, ToSql, params};

use crate::accounts::{Caller, expect_person, take_over};
use crate::crypto::{base64url, same, server_id, sign};
use crate::db::{Db, Error, Outside, Result};
use crate::files::{Desk, Key, Use, save_uses, write_uses};
use crate::json::{Object, Raw, length};
use crate::protocol::{
    CANCELS, DATA_BYTES, DATA_DEPTH, FILES, KEEP_MS, MAX_SAFE, PAGE_BYTES, PAGE_ROWS, SHOWN, Scope, Status, WAIT_MS, is_file_id,
    is_group_id, is_hash, is_item_id, is_service, owner_of,
};

/// 受け取り済みの印を残す長さ。端末の最後の送信分は、これを過ぎても消さない
const OPS_KEEP_MS: i64 = 400 * 24 * 60 * 60 * 1000;
const HISTORY_ROWS: i64 = 100;
/// 1回の同期で、共有の切り替えのために見る、書き直す件の数。超えたら、そこまでの結果だけを返す
const SHARE_ROWS: i64 = 20_000;
/// 返事に付ける、ファイル1つ分の大きさの目安
const FILE_ROW: usize = 160;

pub struct Group {
    id: String,
    service: String,
    pub owner: String,
    scope: Scope,
    stamp: i64,
    seq: i64,
    device: String,
}
impl Group {
    fn read(r: &Row<'_>) -> rusqlite::Result<Group> {
        Ok(Group {
            id: r.get(0)?,
            service: r.get(1)?,
            owner: r.get(2)?,
            scope: scope(r, 3)?,
            stamp: r.get(4)?,
            seq: r.get(5)?,
            device: r.get(6)?,
        })
    }
    pub fn visible_to(&self, person: &str) -> bool {
        self.owner == person || self.scope == Scope::Family
    }
    fn write(&self, out: &mut String) {
        let Group { id, service, owner, stamp, seq, .. } = self;
        let scope = self.scope.as_str();
        let _ = write!(
            out,
            r#"{{"t":"group","group":"{id}","service":"{service}","owner":"{owner}","scope":"{scope}","stamp":{stamp},"seq":{seq}}}"#
        );
    }
}
/// scope の列は、この2つの値しか入らないように、表の側で決めてある
fn scope(r: &Row<'_>, column: usize) -> rusqlite::Result<Scope> {
    Ok(if r.get_ref(column)?.as_str()? == "family" { Scope::Family } else { Scope::Private })
}

#[derive(Clone)]
struct Item {
    group: String,
    id: String,
    /// 消した件なら None
    data: Option<String>,
    deleted: bool,
    ver: String,
    stamp: i64,
    rev: i64,
    seq: i64,
    /// 書いた画面。どの画面にも出ていないはずの版なら None
    device: Option<String>,
    person: String,
    fam: bool,
    recovered: bool,
    born: i64,
    was: Option<String>,
    /// この版が使うファイルの数
    files: i64,
    /// いまの版より前で、家族に最後に見えていた版。消したあと、家族の端末から生き返らせないために覚えておく
    known: Option<String>,
}
impl Item {
    fn read(r: &Row<'_>) -> rusqlite::Result<Item> {
        Ok(Item {
            group: r.get(0)?,
            id: r.get(1)?,
            data: r.get(2)?,
            deleted: r.get(3)?,
            ver: r.get(4)?,
            stamp: r.get(5)?,
            rev: r.get(6)?,
            seq: r.get(7)?,
            device: r.get(8)?,
            person: r.get(9)?,
            fam: r.get(10)?,
            recovered: r.get(11)?,
            born: r.get(12)?,
            was: r.get(13)?,
            files: r.get(14)?,
            known: r.get(15)?,
        })
    }
    /// この版を置き換えるときに、次の版へ引き継ぐ known
    fn known_next(&self) -> Option<String> {
        if self.fam && !self.deleted { Some(self.ver.clone()) } else { self.known.clone() }
    }
    /// 消した印のところにこの版が届いたら、いまの版にしないか。消した版か、消す前に家族に最後に見えていた版
    fn replaced(&self, ver: &str) -> bool {
        [&self.was, &self.known].into_iter().any(|v| v.as_deref() == Some(ver))
    }
    /// 家族には、件がないのと同じに見せる「消した印」か
    fn hidden_from(&self, person: &str, g: &Group) -> bool {
        self.deleted && g.owner != person && !(self.fam && g.scope == Scope::Family)
    }
    /// 持ち主には、消した件が家族に最後に見えていた版も渡す。控えから戻したあとの送り直しに要る
    fn write(&self, db: &Db, mine: bool, out: &mut String) -> Result<()> {
        let Item { group, id, deleted, ver, stamp, rev, born, seq, .. } = self;
        let data = self.data.as_deref().unwrap_or("null");
        let _ = write!(
            out,
            r#"{{"t":"item","group":"{group}","id":"{id}","deleted":{deleted},"data":{data},"ver":"{ver}","stamp":{stamp},"rev":{rev},"born":{born},"seq":{seq},"was":"#
        );
        match &self.was {
            Some(was) => drop(write!(out, "\"{was}\"")),
            None => out.push_str("null"),
        }
        if let Some(known) = self.known.as_ref().filter(|_| mine && self.deleted) {
            let _ = write!(out, r#","known":"{known}""#);
        }
        write_uses(db, self.files, (group, id, ver), out)?;
        out.push('}');
        Ok(())
    }
}

struct Version {
    n: i64,
    group: String,
    id: String,
    data: String,
    ver: String,
    stamp: i64,
    rev: i64,
    person: String,
    fam: bool,
    lost: bool,
    kept_at: i64,
    files: i64,
}
const VERSION: &str = "v.n, v.group_id, v.id, v.data, v.ver, v.stamp, v.rev, v.person, v.fam, v.lost, v.kept_at, v.files";
impl Version {
    fn read(r: &Row<'_>) -> rusqlite::Result<Version> {
        Ok(Version {
            n: r.get(0)?,
            group: r.get(1)?,
            id: r.get(2)?,
            data: r.get(3)?,
            ver: r.get(4)?,
            stamp: r.get(5)?,
            rev: r.get(6)?,
            person: r.get(7)?,
            fam: r.get(8)?,
            lost: r.get(9)?,
            kept_at: r.get(10)?,
            files: r.get(11)?,
        })
    }
    /// 最後の } は付けない
    fn write_open(&self, db: &Db, scope: Scope, out: &mut String) -> Result<()> {
        let Version { group, id, data, ver, stamp, rev, person, lost, .. } = self;
        let owner_only = scope == Scope::Family && !self.fam;
        let _ = write!(
            out,
            r#"{{"group":"{group}","id":"{id}","ver":"{ver}","data":{data},"stamp":{stamp},"rev":{rev},"person":"{person}","lost":{lost},"ownerOnly":{owner_only}"#
        );
        write_uses(db, self.files, (group, id, ver), out)
    }
}

/// 端末に渡す、同期の印
struct Token {
    boot: String,
    /// ここまで受け取った
    seq: i64,
    /// この印を渡したときの、サーバー全体の最後の番号。巻き戻りに気づくのに使う
    high: i64,
    /// 端末が何も持たずに受け取り始めたときの番号。これより前に消えた件は、知らせなくてよい
    floor: i64,
    device: String,
    /// 別のサーバーが渡したもの。署名は確かめられない
    foreign: bool,
}

// ---- 端末から来た値を読む ----

fn text(v: Option<Raw<'_>>) -> Option<String> {
    v?.string().map(|s| s.into_owned())
}
fn id_like(v: Option<Raw<'_>>, ok: fn(&str) -> bool) -> Option<String> {
    text(v).filter(|s| ok(s))
}
/// null か、件の ID の形。どちらでもなければ None
fn id_or_null(v: Option<Raw<'_>>) -> Option<Option<String>> {
    if v?.is_null() { Some(None) } else { id_like(v, is_item_id).map(Some) }
}
/// 安全に数えられる範囲の、0 以上の整数
fn stamp(v: Option<Raw<'_>>) -> Option<i64> {
    v?.number().filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= MAX_SAFE as f64).map(|n| n as i64)
}
fn scope_of(v: Option<Raw<'_>>) -> Option<Scope> {
    Scope::parse(&v?.string()?)
}
fn ids(v: Option<Raw<'_>>, max: usize) -> Option<Vec<String>> {
    v?.array(max)?.into_iter().map(|v| id_like(Some(v), is_item_id)).collect()
}
/// 中身を、預かる形にする。預かれないものは None
fn encode(data: Option<Raw<'_>>) -> Option<String> {
    data?.rewrite(DATA_DEPTH).filter(|s| s.len() <= DATA_BYTES)
}
/// 形を調べていない値で表を引く。前に受け取った uid で、壊れた変更が来たときだけ通る。
/// 文字列でなければ、どの行にも当たらない。SQL に渡せない値は失敗にする
fn lookup(v: Option<Raw<'_>>, first: bool) -> Result<Option<String>> {
    let v = v.ok_or(Error::Unbindable)?;
    let nothing = v.is_null() || v.is_bool() || v.number().is_some() || (first && v.is_empty());
    match v.string() {
        Some(s) => Ok(Some(s.into_owned())),
        None if nothing => Ok(None),
        None => Err(Error::Unbindable),
    }
}

/// 端末の画面にあった版が使っていたファイル
fn uses(v: Option<Raw<'_>>) -> Option<Vec<Use>> {
    let Some(v) = v else { return Some(Vec::new()) };
    let read = |v: Raw<'_>| {
        let u = v.object()?;
        Some(Use { id: id_like(u.get("id"), is_file_id)?, size: stamp(u.get("size"))?, hash: id_like(u.get("hash"), is_hash)?, file: None })
    };
    v.array(FILES)?.into_iter().map(read).collect()
}

/// 端末が送る変更1つ。形は、入れるときに調べる
pub struct Op<'a> {
    pub uid: String,
    pub body: Object<'a>,
}
/// 書いたときに画面に出ていた版
struct Base {
    rev: i64,
    ver: Option<String>,
}
enum Change<'a> {
    Group { service: String },
    Share { scope: Scope, base: i64, seen: Option<String>, shown: Vec<String>, cancels: Vec<String> },
    Put { id: String, data: Option<Raw<'a>>, scope: Scope, base: Base, files: Vec<String> },
    Delete { id: String, base: Base },
}
struct Valid<'a> {
    group: String,
    at: f64,
    change: Change<'a>,
}
impl Valid<'_> {
    /// 断った件（まとまりと ID）が入ってからでないと、入れられない変更か
    fn follows(&self, refused: &[(String, String)]) -> bool {
        refused.iter().any(|(group, item)| {
            *group == self.group
                && match &self.change {
                    Change::Put { id, .. } | Change::Delete { id, .. } => id == item,
                    Change::Share { scope, .. } => *scope == Scope::Family,
                    Change::Group { .. } => false,
                }
        })
    }
}
fn validate<'a>(op: &Object<'a>) -> Option<Valid<'a>> {
    let group = id_like(op.get("group"), is_group_id)?;
    let at = op.get("at")?.number().filter(|n| n.is_finite())?;
    let kind = op.get("kind")?.string()?;
    let change = if kind == "group" {
        Change::Group { service: id_like(op.get("service"), is_service)? }
    } else {
        let rev = stamp(op.get("base"))?;
        let on = || Some((id_like(op.get("id"), is_item_id)?, Base { rev, ver: id_or_null(op.get("baseVer"))? }));
        match &*kind {
            "share" => {
                let seen = op.get("seen")?;
                Change::Share {
                    scope: scope_of(op.get("scope"))?,
                    base: rev,
                    seen: if seen.is_null() { None } else { Some(text(Some(seen))?) },
                    shown: ids(op.get("shown"), SHOWN)?,
                    cancels: ids(op.get("cancels"), CANCELS)?,
                }
            }
            "put" => {
                let (id, base) = on()?;
                let files: Vec<String> = match op.get("files") {
                    None => Vec::new(),
                    list => list?.array(FILES)?.into_iter().map(|v| id_like(Some(v), is_file_id)).collect::<Option<_>>()?,
                };
                if files.iter().collect::<HashSet<_>>().len() < files.len() {
                    return None;
                }
                Change::Put { id, data: op.get("data"), scope: scope_of(op.get("scope"))?, base, files }
            }
            "delete" => {
                let (id, base) = on()?;
                Change::Delete { id, base }
            }
            _ => return None,
        }
    };
    Some(Valid { group, at, change })
}

/// 結果に付ける「いまの件」の大きさの見積もり。1件が何度も出れば、その分を数える。
/// 小さなリクエストで、大きな件を何百回も返させ、読まずにメモリに残す、ということをさせない
#[derive(Default)]
struct Weights {
    items: HashMap<(String, String), (i64, i64)>,
    total: i64,
}
impl Weights {
    /// この変更の結果まで入れた見積もり。返事が大きくなりすぎるなら None。はじめの1つは、いつも入れる。
    /// 切れた所から分かってしまうので、返事に付けないものの大きさは数えない
    fn with(&self, w: &Work<'_>, op: &Object<'_>) -> Result<Option<Weight>> {
        let (Some(group), Some(id)) = (text(op.get("group")), text(op.get("id"))) else { return Ok(Some(None)) };
        let Some(g) = w.group(&group)?.filter(|g| g.visible_to(&w.me.person)) else { return Ok(Some(None)) };
        let theirs = g.owner != w.me.person;
        let find = |sql: &str, more: &[&dyn ToSql]| {
            let args: Vec<&dyn ToSql> = [&group as &dyn ToSql, &id].into_iter().chain(more.iter().copied()).collect();
            w.db.get(sql, args.as_slice(), |r| r.get::<_, Option<i64>>(0)).map(|n| n.flatten().unwrap_or(0))
        };
        let now = find(
            &format!(
                "SELECT octet_length(data) + {FILE_ROW} * files FROM items WHERE group_id = ? AND id = ? AND (deleted = 0 OR fam >= ?)"
            ),
            &[&theirs],
        )?;
        let next = match op.get("data") {
            Some(data) => {
                let files = op.get("files").and_then(|v| v.array(FILES)).map_or(0, |list| list.len());
                i64::try_from(data.size() + files * FILE_ROW).unwrap_or(MAX_SAFE)
            }
            // 消そうとして、見ていない直しがいまの版になることがある
            None => find(
                &format!(
                    "SELECT max(octet_length(data) + {FILE_ROW} * files) FROM versions
                     WHERE group_id = ? AND id = ? AND lost = 1 AND fam >= ? AND kept_at > ?"
                ),
                &[&theirs, &(w.now - KEEP_MS)],
            )?,
        };
        let at = (group, id);
        let (count, known) = self.items.get(&at).copied().unwrap_or_default();
        let next = (count + 1, now.max(next).max(known));
        let total = self.total - count * known + next.0 * next.1;
        Ok((self.items.is_empty() || total <= PAGE_BYTES).then_some(Some((at, next, total))))
    }
    /// 件を返さなかった変更（invalid）は、数えない
    fn add(&mut self, weight: Weight) {
        if let Some((at, next, total)) = weight {
            self.items.insert(at, next);
            self.total = total;
        }
    }
}
/// 件（まとまりと ID）、その件が出る回数と大きさ、全部の量。件のない変更なら None
type Weight = Option<((String, String), (i64, i64), i64)>;

pub struct Room {
    secret: String,
    id: String,
    /// 1回の返事に入れる行数。ふだんは PAGE_ROWS で、試験のときだけ小さくする
    pub page_rows: usize,
}

/// 1つの処理の間だけ使う、部品の組
struct Work<'a> {
    room: &'a Room,
    db: &'a Db,
    now: i64,
    me: &'a Caller,
    files: Desk<'a>,
    /// この処理で、使われ始めたファイル（files の n）
    used: RefCell<Vec<i64>>,
    /// この処理で、共有の切り替えのために見た件と、書き直した件の数
    rows: Cell<i64>,
}
/// 処理の結果。used は「最後に使われた時」をディスクに残す、ファイルの名前
pub struct Done {
    /// 印が、このサーバーの渡したものでなければ None
    pub body: Option<String>,
    pub used: Vec<String>,
}

impl Room {
    pub fn open(files: &Desk<'_>) -> Result<Room> {
        let Desk { db, outside, .. } = *files;
        let secret = db.tx(|| {
            if let Some(kept) = db.get("SELECT value FROM secret", [], |r| r.get(0))? {
                return Ok(kept);
            }
            let mut made = [0; 32];
            outside.random(&mut made);
            let made = base64url(&made);
            db.run("INSERT INTO secret VALUES (?)", [&made])?;
            Ok(made)
        })?;
        // 起動のたびに新しい世代にする。番号は時刻から始めるので、控えから戻す前に配った番号とは重ならない
        db.tx(|| new_boot(db, outside, outside.now() * 1000))?;
        Ok(Room { id: server_id(&secret), secret, page_rows: PAGE_ROWS })
    }
    /// このサーバーの目印。作り直すと変わり、控えから戻しても変わらない
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn sync(&self, files: Desk<'_>, me: &Caller, token: Option<&str>, device_now: f64, ops: &[Op<'_>]) -> Result<Done> {
        self.work(files, me, |w| w.sync(token, device_now, ops))
    }
    /// 端末の印が本当に「失われた時点」を指しているときだけ受け付ける。
    /// 推測で消したり見せたりしない。消すのは、端末が「消した」印を持ち、その印の消した版がいまの版のときだけ。
    /// 「自分だけ」から「家族」には切り替えない。
    pub fn recover(&self, files: Desk<'_>, me: &Caller, token: &str, groups: &[Object<'_>], items: &[Object<'_>]) -> Result<Done> {
        self.work(files, me, |w| w.recover(token, groups, items))
    }
    /// この人に渡した、控えから戻して失われた時点の印か
    pub fn is_lost(&self, files: Desk<'_>, me: &Caller, token: &str) -> Result<bool> {
        let work = self.begin(files, me);
        work.parse_token(token).map_or(Ok(false), |t| Ok(!work.is_intact(&t)?))
    }
    fn begin<'a>(&'a self, files: Desk<'a>, me: &'a Caller) -> Work<'a> {
        Work { room: self, db: files.db, now: files.outside.now(), me, files, used: RefCell::default(), rows: Cell::default() }
    }
    fn work(&self, files: Desk<'_>, me: &Caller, run: impl FnOnce(&Work<'_>) -> Result<Option<String>>) -> Result<Done> {
        files.db.tx(|| {
            let work = self.begin(files, me);
            let body = run(&work)?;
            let mut used = Vec::new();
            for n in work.used.take() {
                used.extend(work.db.get("SELECT name FROM files WHERE n = ?", [n], |r| r.get(0))?);
            }
            Ok(Done { body, used })
        })
    }
}

// ---- 番号と世代 ----

fn seq(db: &Db) -> Result<i64> {
    db.get("SELECT value FROM meta WHERE key = 'seq'", [], |r| r.get(0))?.ok_or(Error::Version)
}

/// 1年分の番号
const YEAR: i64 = 365 * 24 * 60 * 60 * 1_000_000;

/// 署名のない印の番号に、ここまでなら合わせる。番号は時刻（マイクロ秒）から始まるので、2112 年にあたる
const FAR: i64 = 1 << 52;

/// 時計が遅れているときに、配ったかもしれない番号 n より、十分に先の番号。同じ控えに何度戻しても重ならないように、時刻でずらす
fn ahead(n: i64, now: i64) -> i64 {
    n + YEAR + (now * 1000).rem_euclid(YEAR)
}

/// いまの世代を閉じ、from か、最後の番号の次から始まる世代を作る
fn new_boot(db: &Db, outside: &dyn Outside, from: i64) -> Result<()> {
    let mut id = [0; 9];
    outside.random(&mut id);
    let last = seq(db)?;
    let from = (last + 1).max(from);
    db.run("UPDATE boots SET to_seq = ? WHERE to_seq IS NULL", [last])?;
    db.run("INSERT INTO boots VALUES (?, ?, NULL)", params![base64url(&id), from])?;
    db.run("UPDATE meta SET value = ? WHERE key = 'seq'", [from])?;
    Ok(())
}

pub fn next(db: &Db) -> Result<i64> {
    db.get("UPDATE meta SET value = value + 1 WHERE key = 'seq' RETURNING value", [], |r| r.get(0))?.ok_or(Error::Version)
}

impl Work<'_> {
    fn seq(&self) -> Result<i64> {
        seq(self.db)
    }
    fn next(&self) -> Result<i64> {
        next(self.db)
    }
    fn token(&self, seq: i64, floor: i64) -> Result<String> {
        let boot: String = self.db.get("SELECT id FROM boots WHERE to_seq IS NULL", [], |r| r.get(0))?.ok_or(Error::Version)?;
        let body = format!("{boot}:{seq}:{}:{floor}:{}:{}", self.seq()?, self.me.device, self.me.person);
        let signature = sign(&self.room.secret, &body);
        Ok(format!("{body}:{signature}"))
    }
    /// このサーバー（控えから戻す前も含む）が、この人に渡した印だけを読む。
    /// 別のサーバーのデータを持って登録した端末なら、署名の違う印も、失われた時点のものとして読む
    fn parse_token(&self, raw: &str) -> Option<Token> {
        let (body, signature) = raw.rsplit_once(':')?;
        // 署名が合えば、形もこのサーバーが作ったとおり
        let foreign = !same(signature, &sign(&self.room.secret, body));
        if foreign && !self.me.moved {
            return None;
        }
        let [boot, seq, high, floor, device, person] = body.split(':').collect::<Vec<_>>().try_into().ok()?;
        (person == self.me.person).then_some(())?;
        let number = |s: &str| s.parse().ok().filter(|n| (0..=MAX_SAFE).contains(n));
        Some(Token { boot: boot.into(), seq: number(seq)?, high: number(high)?, floor: number(floor)?, device: device.into(), foreign })
    }
    /// 印を渡したあとの変更が、このサーバーから失われていないか
    fn is_intact(&self, t: &Token) -> Result<bool> {
        if t.foreign {
            return Ok(false);
        }
        let to: Option<Option<i64>> = self.db.get("SELECT to_seq FROM boots WHERE id = ?", [&t.boot], |r| r.get(0))?;
        let Some(to) = to else { return Ok(false) };
        let to = if let Some(to) = to { to } else { self.seq()? };
        Ok(t.seq <= t.high && t.high <= to)
    }
    /// この番号の変更を、このサーバーが受け取ったことがあるか（控えから戻して失った分なら false）
    fn knows(&self, rev: i64) -> Result<bool> {
        self.db.has("SELECT 1 FROM boots WHERE from_seq <= ?1 AND ?1 <= coalesce(to_seq, ?2)", [rev, self.seq()?])
    }

    // ---- 読み書きの部品 ----

    fn group(&self, id: &str) -> Result<Option<Group>> {
        group(self.db, id)
    }
    fn item(&self, group: &str, id: &str) -> Result<Option<Item>> {
        self.db.get("SELECT * FROM items WHERE group_id = ? AND id = ?", [group, id], Item::read)
    }
    fn has_version(&self, group: &str, id: &str, ver: &str) -> Result<bool> {
        self.db.has("SELECT 1 FROM versions WHERE group_id = ? AND id = ? AND ver = ?", [group, id, ver])
    }
    fn save(&self, i: &Item) -> Result<()> {
        self.db.run(
            "INSERT OR REPLACE INTO items VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                i.group,
                i.id,
                i.data,
                i.deleted,
                i.ver,
                i.stamp,
                i.rev,
                i.seq,
                i.device,
                i.person,
                i.fam,
                i.recovered,
                i.born,
                i.was,
                i.files,
                i.known
            ],
        )?;
        Ok(())
    }
    fn keep(&self, i: &Item, lost: bool, trash: i64) -> Result<()> {
        if i.data.is_some() {
            self.db.run(
                "INSERT INTO versions (group_id, id, data, ver, stamp, rev, device, person, fam, lost, trash, kept_at, files)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![i.group, i.id, i.data, i.ver, i.stamp, i.rev, i.device, i.person, i.fam, lost, trash, self.now, i.files],
            )?;
        }
        Ok(())
    }
    /// 版が使うファイルを記録する。版を入れる前に呼ぶ
    fn uses(&self, i: &mut Item, uses: &[Use]) -> Result<()> {
        i.files = i64::try_from(uses.len()).unwrap_or(MAX_SAFE);
        save_uses(self.db, (&i.group, &i.id, &i.ver), uses)?;
        self.used.borrow_mut().extend(uses.iter().filter_map(|u| u.file));
        Ok(())
    }
    /// 負けた版を履歴に入れる。件の番号も進めて、「この負けをまだ知らない端末」を見分けられるようにする
    fn keep_loser(&self, cur: Item, loser: Item) -> Result<()> {
        let n = self.next()?;
        self.keep(&Item { rev: n, seq: n, born: n, ..loser }, true, 0)?;
        self.save(&Item { rev: n, seq: n, ..cur })
    }

    fn create_group(&self, id: &str, service: &str, stamp: i64) -> Result<()> {
        self.db.run(
            "INSERT INTO groups VALUES (?, ?, ?, 'private', ?, ?, ?)",
            params![id, service, owner_of(id), stamp, self.next()?, self.me.screen],
        )?;
        Ok(())
    }

    /// 共有を切り替える。見えるかどうかはまとまりの1行で決まるので、一部だけ見える瞬間はない。
    /// 「家族」にしたときは、まとまり→中の件の順に番号を振り直し、家族の端末が次の同期で全部受け取るようにする。
    /// 「自分だけ」の間に消した件や前の版は fam が 0 のままなので、家族には渡らない。
    fn set_scope(&self, g: &Group, scope: Scope, stamp: i64) -> Result<()> {
        let seq = if scope == g.scope { g.seq } else { self.next()? };
        self.db.run(
            "UPDATE groups SET scope = ?, stamp = ?, seq = ?, device = ? WHERE id = ?",
            params![scope.as_str(), stamp, seq, self.me.screen, g.id],
        )?;
        if scope == g.scope || scope == Scope::Private {
            return Ok(());
        }
        // 負けた版があると rev と seq が進んでいるので、rev は振り直し、順番は、家族にも見える born で決める。
        // そうしないと、「自分だけ」の間にどの件で負けたかが、家族に分かる
        let count = self.db.run(
            "UPDATE items SET seq = ?1 + n, rev = ?1 + n, fam = 1
             FROM (SELECT rowid AS at, row_number() OVER (ORDER BY born) AS n FROM items WHERE group_id = ?2 AND deleted = 0)
             WHERE items.rowid = at",
            params![self.seq()?, g.id],
        )?;
        let count = i64::try_from(count).unwrap_or(MAX_SAFE);
        self.db.run("UPDATE meta SET value = value + ? WHERE key = 'seq'", [count])?;
        self.worked(count);
        // 家族の端末は丸ごと受け取り直すので、前に消した件を知らせなくてよい。
        // 「自分だけ」の間に消した件だけを隠すと、隠したことが分かるので、全部を同じに隠す
        self.db.run("UPDATE items SET fam = 0 WHERE group_id = ? AND deleted = 1 AND fam = 1", [&g.id])?;
        Ok(())
    }

    /// いま「家族」にすると、押した人の画面になかった版（shown にない版）が、家族に初めて見えてしまうか
    fn has_unseen(&self, g: &Group, shown: &[String]) -> Result<bool> {
        let shown: HashSet<&str> = shown.iter().map(String::as_str).collect();
        let live: Vec<String> =
            self.db.all("SELECT ver FROM items WHERE group_id = ? AND deleted = 0 AND fam = 0", [&g.id], |r| r.get(0))?;
        Ok(live.iter().any(|ver| !shown.contains(ver.as_str())))
    }
    fn worked(&self, rows: i64) {
        self.rows.set(self.rows.get().saturating_add(rows));
    }

    // ---- 端末からの変更 ----

    fn apply(&self, uid: &str, op: &Valid<'_>, skew: f64) -> Result<Status> {
        // 端末の時計のずれを直した「書いた時刻」。未来にはならない
        let wrote = (op.at + skew).trunc().min(self.now as f64).max(0.0) as i64;
        let g = self.group(&op.group)?;
        if let Change::Group { service } = &op.change {
            if owner_of(&op.group) != self.me.person {
                return Ok(Status::NotFound);
            }
            if g.is_none() {
                self.create_group(&op.group, service, wrote)?;
            }
            return Ok(Status::Ok);
        }
        let Some(g) = g.filter(|g| g.visible_to(&self.me.person)) else { return Ok(Status::NotFound) };
        match &op.change {
            Change::Group { .. } => Ok(Status::Ok),
            Change::Share { scope, base, seen, shown, .. } => self.share(&g, *scope, *base, seen.as_deref(), shown, wrote),
            Change::Put { id, data, scope, base, files } => self.put(&g, uid, id, *data, *scope, base, files, wrote),
            Change::Delete { id, base } => self.delete(&g, uid, id, base, wrote),
        }
    }

    fn share(&self, g: &Group, scope: Scope, base: i64, seen: Option<&str>, shown: &[String], wrote: i64) -> Result<Status> {
        if g.owner != self.me.person {
            return Ok(Status::Forbidden);
        }
        let saw_current = g.seq <= base || g.device == self.me.screen;
        if !saw_current && wrote <= g.stamp {
            return Ok(Status::Ok);
        }
        if scope == Scope::Family && g.scope == Scope::Private {
            // 控えから戻す前に押した共有は、いまの中身を見て押したとは言えない
            if let Some(seen) = seen {
                let intact = match self.parse_token(seen) {
                    Some(t) => self.is_intact(&t)?,
                    None => false,
                };
                if !intact {
                    return Ok(Status::Unseen);
                }
            }
            // 切り替えるには、消した件も含めて、まとまりの全部の件を見る
            let rows = self.db.get("SELECT count(*) FROM items WHERE group_id = ?", [&g.id], |r| r.get(0))?;
            self.worked(rows.unwrap_or_default());
            if self.has_unseen(g, shown)? {
                return Ok(Status::Unseen);
            }
        }
        self.set_scope(g, scope, wrote.max(g.stamp + 1))?;
        Ok(Status::Ok)
    }

    /// 書いた人の画面に、いまの版が出ていたか
    fn saw_current(&self, cur: &Item, base: &Base) -> bool {
        // いまの版になった番号。rev は、負けた版ができたときと「家族」にしたときにも進む
        let since = if cur.recovered { cur.rev } else { cur.born };
        since <= base.rev || base.ver.as_ref() == Some(&cur.ver) || cur.device.as_ref() == Some(&self.me.screen)
    }

    #[expect(clippy::too_many_arguments, reason = "変更1つの中身を、そのまま渡している")]
    fn put(
        &self,
        g: &Group,
        uid: &str,
        id: &str,
        data: Option<Raw<'_>>,
        scope: Scope,
        base: &Base,
        files: &[String],
        wrote: i64,
    ) -> Result<Status> {
        let Some(data) = encode(data) else { return Ok(Status::Invalid) };
        let cur = self.item(&g.id, id)?;
        if let Some(cur) = &cur {
            if cur.ver == uid {
                // 控えから戻したあと、別の端末がこの版を先に送り直していた。書いたのはこの画面なので、そう直しておく
                self.save(&Item { device: Some(self.me.screen.clone()), ..cur.clone() })?;
                return Ok(Status::Ok);
            }
            if self.has_version(&g.id, id, uid)? {
                return Ok(Status::Ok);
            }
        }
        // 「自分だけ」のつもりで書いたものを、黙って家族に見せない
        if scope == Scope::Private && g.scope == Scope::Family {
            return Ok(Status::ScopeChanged);
        }
        let Some(files) = self.files.usable(self.me, &g.id, files)? else { return Ok(Status::NoFile) };
        let mut mine = Item {
            group: g.id.clone(),
            id: id.into(),
            data: Some(data),
            deleted: false,
            ver: uid.into(),
            stamp: wrote,
            rev: 0,
            seq: 0,
            device: Some(self.me.screen.clone()),
            person: self.me.person.clone(),
            fam: g.scope == Scope::Family,
            recovered: false,
            born: 0,
            was: None,
            files: 0,
            known: None,
        };
        self.uses(&mut mine, &files)?;
        if let Some(cur) = cur {
            let saw = self.saw_current(&cur, base);
            // 消した件への書き込みは、消した時刻に関係なく残す
            if !saw && !cur.deleted && wrote <= cur.stamp {
                self.keep_loser(cur, mine)?;
                return Ok(Status::Ok);
            }
            self.keep(&cur, !saw, 0)?;
            // 家族に見えない消した印は、時刻からも分からないように、ない件と同じにする
            mine.stamp = if cur.hidden_from(&self.me.person, g) { wrote } else { wrote.max(cur.stamp + 1) };
            mine.known = cur.known_next();
        }
        let n = self.next()?;
        self.save(&Item { rev: n, seq: n, born: n, ..mine })?;
        Ok(Status::Ok)
    }

    fn delete(&self, g: &Group, uid: &str, id: &str, base: &Base, wrote: i64) -> Result<Status> {
        let Some(cur) = self.item(&g.id, id)?.filter(|cur| !cur.deleted) else { return Ok(Status::Ok) };
        if !self.saw_current(&cur, base) {
            return Ok(Status::Ok); // 知らない間に直されていた。消さずに残す
        }
        let stamp = wrote.max(cur.stamp + 1);
        // いまの版には負けたが、消した人がまだ見ていない直しがあれば、それを残す
        let rival = self.db.get(
            &format!(
                "SELECT {VERSION} FROM versions v WHERE group_id = ? AND id = ? AND lost = 1 AND rev > ? AND device IS NOT ? AND kept_at > ?
                   AND ver IS NOT ? AND fam >= ? ORDER BY stamp DESC, n DESC LIMIT 1"
            ),
            params![g.id, id, base.rev, self.me.screen, self.now - KEEP_MS, base.ver, g.scope == Scope::Family],
            Version::read,
        )?;
        let n = self.next()?;
        if let Some(rival) = rival {
            self.db.run("DELETE FROM versions WHERE n = ?", [rival.n])?;
            self.keep(&cur, false, 0)?;
            self.save(&Item {
                data: Some(rival.data),
                ver: rival.ver,
                // 書いた端末の画面にも、負けたあとは別の版が出ている。まだ誰も見ていないものとして入れる
                device: None,
                person: rival.person,
                fam: rival.fam,
                recovered: false,
                files: rival.files,
                known: cur.known_next(),
                stamp,
                rev: n,
                seq: n,
                born: n,
                ..cur
            })?;
            return Ok(Status::Ok);
        }
        self.bury(g, cur, uid, stamp, false, n)?;
        Ok(Status::Ok)
    }
    fn bury(&self, g: &Group, cur: Item, ver: &str, stamp: i64, recovered: bool, born: i64) -> Result<()> {
        self.keep(&cur, false, if g.scope == Scope::Family { 1 } else { 2 })?;
        let known = cur.known_next();
        let n = self.next()?;
        self.save(&Item {
            data: None,
            deleted: true,
            ver: ver.into(),
            stamp,
            rev: n,
            seq: n,
            device: Some(self.me.screen.clone()),
            person: self.me.person.clone(),
            fam: g.scope == Scope::Family,
            recovered,
            born,
            was: Some(cur.ver),
            files: 0,
            known,
            group: cur.group,
            id: cur.id,
        })
    }

    fn write_result(&self, op: &Op<'_>, status: Status, out: &mut String) -> Result<()> {
        let _ = write!(out, r#"{{"uid":"{}","status":"{}""#, op.uid, status.as_str());
        if status != Status::Invalid {
            self.write_state(&op.body, out)?;
        }
        out.push('}');
        Ok(())
    }
    /// 変更を入れ終えたあとの、まとまりと件の状態
    fn write_state(&self, op: &Object<'_>, out: &mut String) -> Result<()> {
        let Some(group) = lookup(op.get("group"), true)? else { return Ok(()) };
        let Some(g) = self.group(&group)?.filter(|g| g.visible_to(&self.me.person)) else { return Ok(()) };
        // 件の返事にも、まとまりの状態を付ける。件だけが新しいと、端末は「自分だけ」に変わったあとの中身を
        // 「家族」の件だと思い、控えから戻したあとに、そう送り直してしまう
        let mine = g.owner == self.me.person;
        if mine {
            out.push_str(r#","group":"#);
            g.write(out);
        }
        if text(op.get("kind")).is_some_and(|k| k == "group" || k == "share") {
            return Ok(());
        }
        let Some(id) = lookup(op.get("id"), false)? else { return Ok(()) };
        if let Some(i) = self.item(&g.id, &id)?.filter(|i| mine || !i.deleted || i.fam) {
            out.push_str(r#","item":"#);
            i.write(self.db, mine, out)?;
        }
        Ok(())
    }

    fn sync(&self, token: Option<&str>, device_now: f64, ops: &[Op<'_>]) -> Result<Option<String>> {
        let mut from = None;
        if let Some(raw) = token {
            let Some(t) = self.parse_token(raw) else { return Ok(None) };
            if !self.is_intact(&t)? {
                return Ok(Some(r#"{"status":"rewound"}"#.into()));
            }
            if t.device != self.me.device {
                return Ok(Some(format!(r#"{{"status":"resync","token":"{}"}}"#, self.token(0, self.seq()?)?)));
            }
            from = Some(t);
        }

        let mut out = String::from(r#"{"status":"ok","results":["#);
        if !ops.is_empty() {
            let done = self.apply_all(ops, self.now as f64 - device_now)?;
            // 全部入れ終えたあとの状態を返す
            for (n, (op, status)) in ops.iter().zip(done).enumerate() {
                if n > 0 {
                    out.push(',');
                }
                self.write_result(op, status, &mut out)?;
            }
        }
        out.push_str(r#"],"rows":["#);
        let seq = from.as_ref().map_or(0, |t| t.seq);
        let floor = match &from {
            Some(t) => t.floor,
            None => self.seq()?,
        };
        let (last, more) = self.write_page(seq, floor, &mut out)?;
        let token = self.token(last, floor)?;
        let _ = write!(out, r#"],"more":{more},"token":"{token}"}}"#);
        Ok(Some(out))
    }

    fn apply_all(&self, ops: &[Op<'_>], skew: f64) -> Result<Vec<Status>> {
        let device = &self.me.device;
        let batch: i64 = self
            .db
            .get("UPDATE devices SET batch = batch + 1 WHERE id = ? RETURNING batch", [device], |r| r.get(0))?
            .ok_or(Error::Unbindable)?;
        let mut out = Vec::with_capacity(ops.len());
        let mut weights = Weights::default();
        let mut refused: Vec<(String, String)> = Vec::new();
        for op in ops {
            // 返事が大きくなりすぎるなら、ここまでの結果だけを返す。残りは、端末がもう一度送る
            let Some(weight) = weights.with(self, &op.body)? else { break };
            let done: Option<String> =
                self.db.get("SELECT status FROM ops WHERE device = ? AND uid = ?", [device, &op.uid], |r| r.get(0))?;
            if let Some(done) = done {
                self.db.run("UPDATE ops SET batch = ? WHERE device = ? AND uid = ?", params![batch, device, op.uid])?;
                out.push(Status::parse(&done).ok_or(Error::Version)?);
                weights.add(weight);
                continue;
            }
            let valid = validate(&op.body);
            // ファイルがなくて断った変更は、あとでもう一度届く。同じ件の続きや共有を先に入れると、古い中身が勝ったり、
            // 消した件が生き返ったりする。続きが来たら、そこまでの結果だけを返し、残りは送り直してもらう
            if valid.as_ref().is_some_and(|v| v.follows(&refused)) {
                break;
            }
            let status = match &valid {
                Some(valid) => self.apply(&op.uid, valid, skew)?,
                None => Status::Invalid,
            };
            if let Some(Valid { change: Change::Share { cancels, .. }, .. }) = &valid {
                for uid in cancels {
                    self.db.run("INSERT OR IGNORE INTO ops VALUES (?, ?, ?, ?, 'ok')", params![device, uid, batch, self.now])?;
                }
            }
            if status != Status::Invalid {
                weights.add(weight);
            }
            // ファイルが届けば受け取れるので、断ったことを覚えない
            if status == Status::NoFile {
                refused.extend(valid.and_then(|v| match v.change {
                    Change::Put { id, .. } => Some((v.group, id)),
                    _ => None,
                }));
            } else {
                self.db
                    .run("INSERT OR REPLACE INTO ops VALUES (?, ?, ?, ?, ?)", params![device, op.uid, batch, self.now, status.as_str()])?;
            }
            out.push(status);
            // 大きなまとまりの切り替えを並べて、ほかの人を待たせない。残りは、端末がもう一度送る。
            // 切り替えそのものは分けないので、途中までが見えることはない
            if self.rows.get() >= SHARE_ROWS {
                break;
            }
        }
        Ok(out)
    }

    /// seq より後の変更を、番号の順に1ページ分足す。返すのは、どこまで入れたかと、続きがあるか
    fn write_page(&self, seq: i64, floor: i64, out: &mut String) -> Result<(i64, bool)> {
        enum Found {
            Group(Group),
            Item { group: String, id: String },
        }
        let limit = i64::try_from(self.room.page_rows).unwrap_or(i64::MAX - 1) + 1;
        let groups = self.db.all(
            "SELECT g.* FROM groups g WHERE g.seq > ?1 AND (g.owner = ?2 OR g.scope = 'family'
               OR EXISTS (SELECT 1 FROM seen s WHERE s.device = ?3 AND s.group_id = g.id))
             ORDER BY g.seq LIMIT ?4",
            params![seq, self.me.person, self.me.device, limit],
            Group::read,
        )?;
        let mut found: Vec<(i64, i64, Found)> = groups.into_iter().map(|g| (g.seq, 200, Found::Group(g))).collect();
        // 中身は大きいので、入れると決まった分だけを読む
        found.extend(self.db.all(
            "SELECT i.seq, i.group_id, i.id, coalesce(length(i.data), 0) + ?5 * i.files
             FROM items i JOIN groups g ON g.id = i.group_id
             WHERE i.seq > ?1 AND (g.owner = ?2 OR (g.scope = 'family' AND (i.deleted = 0 OR i.fam = 1)))
               AND (i.deleted = 0 OR i.seq > ?3)
             ORDER BY i.seq LIMIT ?4",
            params![seq, self.me.person, floor, limit, FILE_ROW as i64],
            |r| Ok((r.get(0)?, r.get::<_, i64>(3)? + 200, Found::Item { group: r.get(1)?, id: r.get(2)? })),
        )?);
        found.sort_by_key(|(seq, ..)| *seq);

        let mut bytes = 0;
        let mut last = seq;
        for (rows, (seq, size, what)) in found.into_iter().enumerate() {
            if rows >= self.room.page_rows || (rows > 0 && bytes + size > PAGE_BYTES) {
                return Ok((last, true));
            }
            if rows > 0 {
                out.push(',');
            }
            match what {
                Found::Group(g) => self.write_group_row(&g, out)?,
                Found::Item { group, id } => {
                    let mine = owner_of(&group) == self.me.person;
                    self.item(&group, &id)?.ok_or(Error::Version)?.write(self.db, mine, out)?;
                }
            }
            bytes += size;
            last = seq;
        }
        Ok((self.seq()?, false))
    }
    fn write_group_row(&self, g: &Group, out: &mut String) -> Result<()> {
        if !g.visible_to(&self.me.person) {
            let _ = write!(out, r#"{{"t":"gone","group":"{}","seq":{}}}"#, g.id, g.seq);
            return Ok(());
        }
        if g.owner != self.me.person && self.db.run("INSERT OR IGNORE INTO seen VALUES (?, ?)", [&self.me.device, &g.id])? > 0 {
            // 渡した記録も「控えから戻すと失われるもの」なので、番号を進めて巻き戻りに気づけるようにする
            self.next()?;
        }
        g.write(out);
        Ok(())
    }

    // ---- 控えから戻したあとの送り直し ----

    fn recover(&self, token: &str, groups: &[Object<'_>], items: &[Object<'_>]) -> Result<Option<String>> {
        let Some(from) = self.parse_token(token) else { return Ok(None) };
        if self.is_intact(&from)? {
            return Ok(None);
        }
        // 時計が遅れていると、いまの番号が、前に配った番号より小さいことがある。失われた番号を「知っている番号」と
        // 取り違えないように、進める。ほかの端末は、この端末より先の番号を持っているかもしれないので、すぐ次からにはしない
        // 署名のない印の、ありえないほど先の番号には合わせない。合わせると、このサーバーの番号を使い切らされる。
        // いまの時刻とは比べない。時計がひどく遅れていると、正しい端末の番号にも合わせられず、これから書く版が古い版に負ける
        let far = from.foreign && from.high > FAR;
        if from.high > self.seq()? && !far {
            new_boot(self.db, self.files.outside, ahead(from.high, self.now))?;
        }
        let mut out = String::from(r#"{"groups":["#);
        let push = |out: &mut String, n: usize, status: Status| {
            let _ = write!(out, "{}\"{}\"", if n > 0 { "," } else { "" }, status.as_str());
        };
        for (n, r) in groups.iter().enumerate() {
            push(&mut out, n, self.recover_group(r)?);
        }
        out.push_str(r#"],"items":["#);
        for (n, r) in items.iter().enumerate() {
            push(&mut out, n, self.recover_item(r, far)?);
        }
        let _ = write!(out, r#"],"token":"{}"}}"#, self.token(0, self.seq()?)?);
        Ok(Some(out))
    }

    fn recover_group(&self, r: &Object<'_>) -> Result<Status> {
        let read = || {
            let group = id_like(r.get("group"), is_group_id)?;
            let service = id_like(r.get("service"), is_service)?;
            Some((group, service, scope_of(r.get("scope"))?, stamp(r.get("stamp"))?, stamp(r.get("rev"))?))
        };
        let Some((group, service, scope, stamp, rev)) = read() else { return Ok(Status::Invalid) };
        let owner = owner_of(&group);
        let g = self.group(&group)?;
        if owner != self.me.person {
            // 家族の端末は、失われたまとまりを持ち主の「自分だけ」として作り直せるだけ。もうあっても、同じ返事をする
            // 作り直したサーバーでは、持ち主がまだつないでいないことがある
            if self.me.moved {
                expect_person(self.db, self.now, owner)?;
            } else if !self.db.has("SELECT 1 FROM people WHERE id = ?", [owner])? {
                return Ok(Status::NotFound);
            }
            if g.is_none() {
                self.create_group(&group, &service, 0)?;
            }
            return Ok(Status::Ok);
        }
        let stamp = stamp.min(self.latest()?);
        let Some(g) = g else {
            let private = scope == Scope::Private;
            self.create_group(&group, &service, if private { stamp } else { 0 })?;
            return Ok(if private { Status::Ok } else { Status::Unseen });
        };
        if self.knows(rev)? || stamp <= g.stamp {
            return Ok(Status::Ok); // サーバーのほうが新しい
        }
        if scope == Scope::Family && g.scope == Scope::Private {
            return Ok(Status::Unseen);
        }
        self.set_scope(&g, scope, stamp)?;
        Ok(Status::Ok)
    }

    /// 送り直されたものの時刻として、認める一番遅いもの。時計が遅れた機械に戻すと、いまの時刻は、控えの中の時刻より前のことがある。
    /// いまの時刻で切り詰めると、控えのあとに「自分だけ」に戻したことが、古い切り替えに負けてしまう。番号は、配ったどの時刻よりも先に進んでいる
    fn latest(&self) -> Result<i64> {
        Ok(self.now.max(self.seq()? / 1000))
    }

    /// 決まりは docs/design.md の「巻き戻り」の表のとおり。far なら、印の番号が、いまの時刻からは信じられない
    fn recover_item(&self, r: &Object<'_>, far: bool) -> Result<Status> {
        let read = || {
            let group = id_like(r.get("group"), is_group_id)?;
            let id = id_like(r.get("id"), is_item_id)?;
            let ver = id_like(r.get("ver"), is_item_id)?;
            let was = id_or_null(r.get("was"))?;
            let known = r.get("known").map_or(Some(None), |v| id_or_null(Some(v)))?;
            let deleted = r.get("deleted").is_some_and(Raw::truthy);
            let data = if deleted { None } else { Some(encode(r.get("data"))?) };
            Some((
                Item {
                    group,
                    id,
                    data,
                    deleted,
                    ver,
                    stamp: stamp(r.get("stamp"))?,
                    rev: 0,
                    seq: 0,
                    // 送り直したのは、受け取っただけの端末かもしれない。書いた端末とみなすと、
                    // この版を見る前に押した削除が「見て消した」ことになり、消えてしまう
                    device: None,
                    person: self.me.person.clone(),
                    fam: false,
                    recovered: true,
                    born: stamp(r.get("born"))?,
                    was,
                    files: 0,
                    known,
                },
                stamp(r.get("rev"))?,
                scope_of(r.get("scope"))?,
                if deleted { Vec::new() } else { uses(r.get("files"))? },
            ))
        };
        let Some((mut next, rev, scope, mut files)) = read() else { return Ok(Status::Invalid) };
        next.stamp = next.stamp.min(self.latest()?);
        // まだ配っていない番号を名乗る版は、ずっと勝ち続けてしまう。正しい端末の番号は、印の high より大きくない。
        // high に合わせていないときは、正しい端末の版まで断ってしまうので、そのまま受け取る
        if next.born > self.seq()? && !far {
            return Ok(Status::Invalid);
        }
        let Some(g) = self.group(&next.group)? else { return Ok(Status::NotFound) };
        let visible = g.visible_to(&self.me.person);
        let mine = g.owner == self.me.person;
        next.fam = g.scope == Scope::Family || !mine;
        let cur = self.item(&next.group, &next.id)?;
        // 知っている番号の版は、もう新しい版か、消した印に置き換わっている。rev だけが控えのあとに進んだ版もあるので、born も見る。
        // 件は印だけになっても残るので、件がないのに知っている番号を言うのは、家族の作り話だけ。印があるかを教えないように、同じ扱いにする
        if cur.as_ref().is_some_and(|cur| cur.ver == next.ver)
            || ((cur.is_some() || !mine) && (self.knows(rev)? || self.knows(next.born)?))
        {
            return Ok(Status::Ok);
        }

        if next.deleted {
            match cur {
                Some(cur) if !cur.deleted && visible && Some(&cur.ver) == next.was.as_ref() => {
                    let stamp = next.stamp.max(cur.stamp + 1);
                    self.bury(&g, cur, &next.ver, stamp, true, next.born)?;
                }
                // サーバーにない件の印は、あとから届く同じ版を消すために残す。家族が知らない件かもしれないので、家族には渡さない
                None if mine => {
                    let n = self.next()?;
                    self.save(&Item { fam: false, rev: n, seq: n, ..next })?;
                }
                _ => {}
            }
            return Ok(Status::Ok);
        }

        for u in &mut files {
            u.file = self.files.recall(&Key { group: next.group.clone(), id: u.id.clone() }, u.size, &u.hash)?;
        }
        let narrowed = mine && scope == Scope::Private && g.scope == Scope::Family;
        if let Some(cur) = cur {
            // 履歴にもうあるか。あれば、負けた版か（見て書き直された版や、消した版なら false）
            let kept: Option<bool> = self.db.get(
                "SELECT lost FROM versions WHERE group_id = ? AND id = ? AND ver = ?",
                [&next.group, &next.id, &next.ver],
                |r| r.get(0),
            )?;
            let waiting = kept.is_some();
            let hidden = cur.hidden_from(&self.me.person, &g);
            if cur.deleted && (cur.replaced(&next.ver) || (hidden && waiting)) {
                // 消した印だけが先に戻っていた。中身はここで初めて届いたので、ほかの消した件と同じく、ゴミ箱から戻せるようにする
                if !waiting {
                    self.uses(&mut next, &files)?;
                    self.keep(&Item { fam: !mine, ..next }, false, 1)?;
                }
                return Ok(Status::Ok);
            }
            next.known = cur.known_next();
            if hidden {
                // 家族には、件がないのと同じ結果にする
                self.uses(&mut next, &files)?;
                let n = self.next()?;
                self.save(&Item { rev: n, seq: n, ..next })?;
                return Ok(Status::Ok);
            }
            // born は、送り直されても変わらない。サーバーが知らない番号は控えのあとに付いたもので、番号は時刻の順に進むので、大きければ新しい。
            // stamp は、消した印を越えるために進んだり、隠した印のあとで戻ったりするので、当てにしない。
            // いまの版が、戻したあとに書かれたものなら、番号はいつも大きい。どちらが先か分からないので、stamp で比べる。
            // もう見て書き直された版なら、先だと分かっているので比べない
            let newer = next.born > cur.born || (!cur.recovered && kept != Some(false) && next.stamp > cur.stamp);
            // 履歴にあるのに、いまの版より新しいのは、家族の端末が先に、見えないまとまりの履歴へ戻した版。
            // まとまりが見える端末が同じ版を送ってきたら、いまの版にする
            if waiting && (!visible || !newer) {
                return Ok(Status::Ok);
            }
            if narrowed {
                return Ok(Status::ScopeChanged);
            }
            // 見えないまとまりには、いまの版を動かさず、持ち主の履歴に入れるだけにする
            if !visible || (!cur.deleted && !newer) {
                self.uses(&mut next, &files)?;
                self.keep_loser(cur, next)?;
                return Ok(Status::Ok);
            }
            next.stamp = next.stamp.max(cur.stamp + 1);
            if waiting {
                self.db.run("DELETE FROM versions WHERE group_id = ? AND id = ? AND ver = ?", [&next.group, &next.id, &next.ver])?;
            }
            // 時刻だけで負けた版は、勝った版を書いた人が見ていない。勝った版が消されたら、いまの版に戻せるようにする
            self.keep(&cur, cur.born > next.born, 0)?;
        } else if narrowed {
            return Ok(Status::ScopeChanged);
        }
        self.uses(&mut next, &files)?;
        let n = self.next()?;
        self.save(&Item { rev: n, seq: n, ..next })?;
        Ok(Status::Ok)
    }
}

pub fn group(db: &Db, id: &str) -> Result<Option<Group>> {
    db.get("SELECT * FROM groups WHERE id = ?", [id], Group::read)
}

// ---- 履歴とゴミ箱（戻すのは、端末からのふつうの書き込み） ----

/// 見えない、存在しない、どちらでも空を返す
pub fn history(db: &Db, now: i64, me: &Caller, id: (&str, &str), before: Option<i64>) -> Result<String> {
    let mut out = String::from(r#"{"versions":["#);
    let mut next = None;
    if let Some(g) = group(db, id.0)?.filter(|g| g.visible_to(&me.person)) {
        let rows = db.all(
            &format!("SELECT {VERSION} FROM versions v WHERE group_id = ? AND id = ? AND fam >= ? AND kept_at > ? AND n < ? ORDER BY n DESC LIMIT ?"),
            params![id.0, id.1, g.owner != me.person, now - KEEP_MS, before.unwrap_or(MAX_SAFE), HISTORY_ROWS],
            Version::read,
        )?;
        let count = cut(&rows, |v| v, &mut next);
        for (n, v) in rows[..count].iter().enumerate() {
            if n > 0 {
                out.push(',');
            }
            v.write_open(db, g.scope, &mut out)?;
            out.push('}');
        }
    }
    close_page(&mut out, next);
    Ok(out)
}

pub fn trash(db: &Db, now: i64, me: &Caller, before: Option<i64>) -> Result<String> {
    let rows = db.all(
        &format!(
            "SELECT {VERSION}, g.service, g.scope FROM versions v
             JOIN items i ON i.group_id = v.group_id AND i.id = v.id
             JOIN groups g ON g.id = v.group_id
             WHERE v.trash > 0 AND i.deleted = 1 AND v.kept_at > ?1 AND v.n < ?2
               AND (g.owner = ?3 OR (g.scope = 'family' AND v.trash = 1 AND v.fam = 1))
               AND v.n = (SELECT max(n) FROM versions w WHERE w.group_id = v.group_id AND w.id = v.id
                 AND (w.trash = 1 OR (w.trash = 2 AND g.owner = ?3)))
             ORDER BY v.n DESC LIMIT ?4"
        ),
        params![now - KEEP_MS, before.unwrap_or(MAX_SAFE), me.person, HISTORY_ROWS],
        |r| Ok((Version::read(r)?, r.get::<_, String>(12)?, scope(r, 13)?)),
    )?;
    let mut next = None;
    let count = cut(&rows, |(v, ..)| v, &mut next);
    let mut out = String::from(r#"{"items":["#);
    for (n, (v, service, scope)) in rows[..count].iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        v.write_open(db, *scope, &mut out)?;
        let _ = write!(out, r#","service":"{service}","deletedAt":{}}}"#, v.kept_at);
    }
    close_page(&mut out, next);
    Ok(out)
}

/// 1回の返事に入れる行の数を決める。続きがあれば、next に印を入れる
fn cut<T>(rows: &[T], version: fn(&T) -> &Version, next: &mut Option<i64>) -> usize {
    let mut bytes = 0;
    let mut count = 0;
    for r in rows {
        bytes += length(&version(r).data) + FILE_ROW * usize::try_from(version(r).files).unwrap_or(0);
        if count > 0 && i64::try_from(bytes).unwrap_or(i64::MAX) > PAGE_BYTES {
            break;
        }
        count += 1;
    }
    if count < rows.len() || rows.len() as i64 == HISTORY_ROWS {
        *next = Some(version(&rows[count - 1]).n);
    }
    count
}
fn close_page(out: &mut String, next: Option<i64>) {
    let _ = match next {
        Some(n) => write!(out, r#"],"next":{n}}}"#),
        None => write!(out, r#"],"next":null}}"#),
    };
}

// ---- 控えから戻すとき ----

/// 控えの写しを、置き換える前に直す。日付を戻した時刻にそろえ、古い控えでも、起動したとたんに期限が切れないようにする
pub fn restored(db: &Db, now: i64) -> Result<()> {
    db.tx(|| {
        db.run("UPDATE versions SET kept_at = ?", [now])?;
        // 待っていたものを先に尋ねられて記録に戻したファイルは、先の時刻になっている。縮めない
        db.run("UPDATE files SET at = max(?1, min(at, ?2))", [now, now + WAIT_MS - KEEP_MS])?;
        // 「すぐ消す」の途中だったものも、控えのあとで使われていたかもしれない
        db.run("UPDATE strays SET till = ?, due = 0 WHERE whole = 1", [now + WAIT_MS])?;
        db.run("UPDATE ops SET at = ?", [now])?;
        // 送りかけは、控えに入れていない。ディスクに同じ名前のものがあっても、どの部分が書けているかは分からないので、はじめから送ってもらう
        db.run("DELETE FROM parts", [])?;
        // 作り直したあとで控えが見つかったのなら、端末は、作り直したサーバーの印を持っている
        take_over(db)?;
        // 記録のないファイルは、起動のときに数える
        db.run("INSERT OR IGNORE INTO meta VALUES ('uncounted', 1)", [])?;
        // 控えのあとに使った番号が、また使えるようにならないように
        db.run("DELETE FROM codes", [])?;
        // 時計が遅れていると、控えのあとに配った番号を、もう一度配ってしまう
        let last = seq(db)?;
        if now * 1000 <= last {
            db.run("UPDATE boots SET to_seq = ? WHERE to_seq IS NULL", [last])?;
            db.run("UPDATE meta SET value = ? WHERE key = 'seq'", [ahead(last, now)])?;
        }
        Ok(())
    })
}

// ---- 掃除 ----

/// 30日を過ぎた中身を消す
pub fn sweep(files: &Desk<'_>) -> Result<()> {
    let (db, now) = (files.db, files.outside.now());
    db.tx(|| {
        files.sweep()?;
        db.run("DELETE FROM versions WHERE kept_at <= ?", [now - KEEP_MS])?;
        db.run("DELETE FROM codes WHERE expires_at <= ?", [now])?;
        db.run("DELETE FROM ops WHERE at <= ? AND batch < (SELECT batch FROM devices d WHERE d.id = ops.device)", [now - OPS_KEEP_MS])?;
        Ok(())
    })
}

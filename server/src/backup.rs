//! 控えを取る、確認する、戻す。決まりは docs/design.md の「控え」にある

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::io::{self, ErrorKind};
use std::path::Path;

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};

use crate::crypto::{hex, server_id};
use crate::db::{self, Db, Outside, SCHEMA_VERSION};
use crate::disk::is_name;
use crate::log::iso;
use crate::room;
use crate::shelf::Shelf;

const MARK: &str = "eiscloud-backup";
const DAY: i64 = 24 * 60 * 60 * 1000;
/// 前からあるファイルのうち、毎回読み直す割合（30 分の 1）
const RECHECK: u64 = 30;
/// 完成している控えのうち、場所を空けるためには消さない数
const SAFE: usize = 2;
/// データベースを1回に写す量（ページ）
const PAGES: i32 = 256;
/// 一覧の、1行の大きさの目安
const LINE: u64 = 128;
/// データベースの写しを、1回に読み書きする量
const DB_PART: u64 = 4 * 1024 * 1024;

/// 失敗の種類。中身や名前は入れない
#[derive(Debug, PartialEq, Eq)]
pub struct Failed(pub String);
impl From<db::Error> for Failed {
    fn from(e: db::Error) -> Failed {
        Failed(e.kind())
    }
}
impl From<rusqlite::Error> for Failed {
    fn from(e: rusqlite::Error) -> Failed {
        db::Error::from(e).into()
    }
}
pub type Result<T> = std::result::Result<T, Failed>;
fn failed<T>(kind: &str) -> Result<T> {
    Err(Failed(kind.into()))
}
/// 控えの置き場所での失敗
fn there(e: io::Error) -> Failed {
    Failed(format!("backup:{:?}", e.kind()))
}
/// サーバーの側での失敗
fn here(e: io::Error) -> Failed {
    Failed(format!("server:{:?}", e.kind()))
}

/// サーバーのデータの場所
pub struct Home<'a> {
    pub db: &'a Path,
    /// データベースのあるフォルダ
    pub dir: &'a dyn Shelf,
    /// ファイルを置くフォルダ
    pub files: &'a dyn Shelf,
    /// 部分の大きさ
    pub part: u64,
}
impl Home<'_> {
    fn name(&self, more: &str) -> String {
        format!("{}{more}", self.db.file_name().unwrap_or_default().to_string_lossy())
    }
    fn beside(&self, more: &str) -> std::path::PathBuf {
        self.db.with_file_name(self.name(more))
    }
}
pub struct Rules {
    /// 全部で、ここまで置く
    pub limit: u64,
    pub days: usize,
    pub weeks: usize,
    /// はじめての場所
    pub new: bool,
}

// ---- 中身とハッシュ ----

type Id = [u8; 16];
type Hash = [u8; 32];
#[derive(Clone, Copy, PartialEq, Eq)]
struct Body {
    size: u64,
    hash: Hash,
}
fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let mut out = [0; N];
    if s.len() != 2 * N || !s.is_ascii() {
        return None;
    }
    for (n, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * n..2 * n + 2], 16).ok()?;
    }
    Some(out)
}
fn in_files(id: &Id) -> String {
    format!("files/{}", hex(id))
}
fn in_whole(id: &Id) -> String {
    format!("whole/{}", hex(id))
}

/// 部分ごとのハッシュを並べたもののハッシュ。files.rs の root と同じ
#[derive(Default)]
struct Root(Sha256);
impl Root {
    fn add(&mut self, part: &[u8]) {
        self.0.update(hex(&Sha256::digest(part)));
    }
    fn done(self) -> Hash {
        self.0.finalize().into()
    }
}
fn pieces(size: u64, part: u64) -> impl Iterator<Item = (u64, usize)> {
    (0..size.div_ceil(part)).map(move |n| (n * part, usize::try_from(part.min(size - n * part)).unwrap_or(0)))
}
fn hash_of(shelf: &dyn Shelf, path: &str, size: u64, part: u64) -> io::Result<Hash> {
    let mut root = Root::default();
    for (at, len) in pieces(size, part) {
        root.add(&shelf.read(path, at, len)?);
    }
    Ok(root.done())
}
/// 書いてあるはずのものと同じか。読めなければ Err。読めないだけのものを、壊れているとはみなさない
fn is_same(shelf: &dyn Shelf, path: &str, body: &Body, part: u64) -> io::Result<bool> {
    Ok(shelf.size(path)? == Some(body.size) && hash_of(shelf, path, body.size, part)? == body.hash)
}

enum Copied {
    Done,
    /// 元にない
    Gone,
    /// 元の中身が、言われたものと違う
    Broken,
    /// 元を読めない
    Unread,
}
/// 書きかけの名前に写し、読み直して確認してから、名前を変える。前の書きかけがあれば、続きから。
/// 良いものがもうある所へ、壊れたものを上書きすることはない。返す失敗は、書く側のもの
fn copy(from: &dyn Shelf, source: &str, to: &dyn Shelf, target: &str, body: &Body, part: u64) -> io::Result<Copied> {
    let half = format!("{target}.part");
    let mut have = to.size(&half)?.filter(|have| *have <= body.size).map_or(0, |have| have / part * part);
    if have == 0 {
        to.remove(&half)?;
    }
    loop {
        let mut root = Root::default();
        for (at, len) in pieces(body.size, part) {
            if at < have {
                root.add(&to.read(&half, at, len)?);
                continue;
            }
            match from.read(source, at, len) {
                Ok(bytes) => {
                    root.add(&bytes);
                    to.write(&half, at, &bytes)?;
                }
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Copied::Gone),
                Err(_) => {
                    to.remove(&half)?;
                    return Ok(Copied::Unread);
                }
            }
        }
        if body.size == 0 {
            if from.size(source)?.is_none() {
                return Ok(Copied::Gone);
            }
            to.write(&half, 0, &[])?;
        }
        if root.done() == body.hash {
            break;
        }
        to.remove(&half)?;
        if have == 0 {
            return Ok(Copied::Broken);
        }
        have = 0; // 書きかけのほうが壊れていた。はじめから
    }
    if !is_same(to, &half, body, part)? {
        to.remove(&half)?;
        return Err(ErrorKind::InvalidData.into());
    }
    to.rename(&half, target)?;
    Ok(Copied::Done)
}

// ---- 一覧 ----

/// 1回分の控え
struct Generation {
    name: String,
    /// 取った順。時計がおかしくなっても、あとから取ったものほど大きい
    n: i64,
    /// 取った日時
    at: i64,
    /// 取ったときに、サーバーの側で中身がないか壊れていて、入れられなかったファイルの数
    lacking: usize,
    /// 前からあるファイルを、ここまで読み直した
    checked: Id,
    /// 前の世代の写しを、ここまで読み直した（その世代の n）
    checked_db: i64,
    db: Body,
    files: Vec<Id>,
    /// 一覧と写しの大きさ
    size: u64,
}
/// 名前には、NTFS でも使える文字だけを使う
fn name_of(at: i64) -> String {
    iso(at)[..19].replace(['-', ':'], "").replace('T', "-")
}
fn write_list(g: &Generation, bodies: &HashMap<Id, Body>) -> String {
    let mut out = format!(
        "eiscloud-backup 1\nn {}\nat {}\nlacking {}\nchecked {} {}\ndb {} {}\n",
        g.n,
        g.at,
        g.lacking,
        hex(&g.checked),
        g.checked_db,
        g.db.size,
        hex(&g.db.hash)
    );
    for id in &g.files {
        if let Some(b) = bodies.get(id) {
            let _ = writeln!(out, "{} {} {}", hex(id), b.size, hex(&b.hash));
        }
    }
    let end = hex(&Sha256::digest(&out));
    let _ = writeln!(out, "end {end}");
    out
}
/// 途中で切れたもの、書き換わったものは None
fn read_list(name: &str, text: &str, bodies: &mut HashMap<Id, Body>) -> Option<Generation> {
    let end = text.strip_suffix('\n')?.rfind('\n')? + 1;
    let (body, last) = text.split_at(end);
    if last.trim_end().strip_prefix("end ")? != hex(&Sha256::digest(body)) {
        return None;
    }
    let mut lines = body.lines();
    if lines.next()? != "eiscloud-backup 1" {
        return None;
    }
    let mut field = |key: &str| lines.next()?.strip_prefix(key)?.strip_prefix(' ');
    let (n, at, lacking) = (field("n")?.parse().ok()?, field("at")?.parse().ok()?, field("lacking")?.parse().ok()?);
    let (checked, checked_db) = field("checked")?.split_once(' ')?;
    let (checked, checked_db) = (unhex(checked)?, checked_db.parse().ok()?);
    let body_of = |s: &str| {
        let (size, hash) = s.split_once(' ')?;
        Some(Body { size: size.parse().ok()?, hash: unhex(hash)? })
    };
    let db = body_of(field("db")?)?;
    let mut files = Vec::new();
    for line in lines {
        let (id, rest) = line.split_once(' ')?;
        let id = unhex(id)?;
        bodies.insert(id, body_of(rest)?);
        files.push(id);
    }
    Some(Generation { name: name.into(), n, at, lacking, checked, checked_db, size: db.size + text.len() as u64, db, files })
}

/// 控えの置き場所に、いまあるもの
struct Store {
    /// 古い順
    generations: Vec<Generation>,
    /// 一覧が壊れているか、写しがない世代
    damaged: Vec<String>,
    /// 一覧を読めなかった世代。壊れているとは限らない
    unread: Vec<String>,
    /// どれかの世代が使うファイル
    bodies: HashMap<Id, Body>,
    /// いちばん上にある、名前と大きさ
    top: Vec<(String, u64)>,
}
impl Store {
    /// 上にあるもののうち、どの世代のものでもないもの。書きかけと、外した世代の残り
    fn leftovers(&self) -> Vec<(String, u64)> {
        let known: HashSet<String> = self.generations.iter().flat_map(|g| [format!("{}.list", g.name), format!("{}.db", g.name)]).collect();
        let ours = |file: &str| [".list", ".db", ".bad", ".part"].iter().any(|end| file.ends_with(end));
        self.top.iter().filter(|(file, _)| ours(file) && !known.contains(file)).cloned().collect()
    }
}
/// 一覧を読む。中身が違うか、写しがなければ None。読めなければ Err
fn read_generation(
    to: &dyn Shelf,
    top: &[(String, u64)],
    name: &str,
    end: &str,
    bodies: &mut HashMap<Id, Body>,
) -> io::Result<Option<Generation>> {
    let size_of = |file: String| top.iter().find(|(f, _)| *f == file).map(|(_, size)| *size);
    let Some(size) = size_of(format!("{name}{end}")) else { return Ok(None) };
    let bytes = if size == 0 { Vec::new() } else { to.read(&format!("{name}{end}"), 0, usize::try_from(size).unwrap_or(0))? };
    let read = String::from_utf8(bytes).ok().and_then(|text| read_list(name, &text, bodies));
    Ok(read.filter(|g| size_of(format!("{name}.db")) == Some(g.db.size)))
}
/// 一覧も写しも、合っているか
fn is_whole(to: &dyn Shelf, top: &[(String, u64)], name: &str, end: &str) -> io::Result<bool> {
    let g = read_generation(to, top, name, end, &mut HashMap::new())?;
    g.map_or(Ok(false), |g| is_same(to, &format!("{name}.db"), &g.db, DB_PART))
}
fn read_store(to: &dyn Shelf) -> Result<Store> {
    let mut top = to.list("").map_err(there)?;
    top.sort();
    let mut out = Store { generations: Vec::new(), damaged: Vec::new(), unread: Vec::new(), bodies: HashMap::new(), top };
    for name in out.top.iter().filter_map(|(file, _)| file.strip_suffix(".list")) {
        match read_generation(to, &out.top, name, ".list", &mut out.bodies) {
            Ok(Some(g)) => out.generations.push(g),
            Ok(None) => out.damaged.push(name.into()),
            Err(_) => out.unread.push(name.into()),
        }
    }
    out.generations.sort_by_key(|g| (g.n, g.at));
    Ok(out)
}
fn read_mark(to: &dyn Shelf) -> Result<Option<String>> {
    let Some(size) = to.size(MARK).map_err(there)? else { return Ok(None) };
    let bytes = to.read(MARK, 0, usize::try_from(size.min(200)).unwrap_or(0)).map_err(there)?;
    Ok(String::from_utf8(bytes).ok().and_then(|s| Some(s.trim_end().strip_prefix("eiscloud-backup ")?.to_owned())))
}
/// 小さなものを、読み直して確認してから置く
fn put(to: &dyn Shelf, path: &str, text: &str) -> io::Result<()> {
    let half = format!("{path}.part");
    to.remove(&half)?;
    to.write(&half, 0, text.as_bytes())?;
    if to.read(&half, 0, text.len())? != text.as_bytes() {
        return Err(ErrorKind::InvalidData.into());
    }
    to.rename(&half, path)?;
    to.sync_dir("")
}

/// 残す世代。日ごとに days 個と、それより前から、週ごとに weeks 個。どちらも、その日と週の中で一番新しいもの。
/// 一番新しい SAFE 個は、数によらず残す。all は、取った順と日時で、古い順。
/// 日と週は、取った日時で数え、新しいか古いかは、取った順で決める。時計が1度おかしくなっても、そのあとの控えは日ごとに残る
fn kept(all: &[(i64, i64)], days: usize, weeks: usize) -> HashSet<i64> {
    let mut out: HashSet<i64> = all.iter().rev().take(SAFE).map(|(n, _)| *n).collect();
    let mut seen = HashSet::new();
    let mut oldest = i64::MAX;
    for (n, at) in all.iter().rev() {
        if seen.len() < days && seen.insert(at.div_euclid(DAY)) {
            out.insert(*n);
            oldest = *n;
        }
    }
    seen.clear();
    for (n, at) in all.iter().rev().filter(|(n, _)| *n < oldest) {
        // 1970-01-01 は木曜日。月曜日で区切る
        if seen.len() < weeks && seen.insert((at.div_euclid(DAY) + 3).div_euclid(7)) {
            out.insert(*n);
        }
    }
    out
}

// ---- 控えを取る ----

#[derive(Default)]
pub struct Report {
    /// 控えができて、壊れたものも見つからなかった
    pub ok: bool,
    /// 控えができた
    pub saved: bool,
    pub error: Option<String>,
    pub at: i64,
    /// 控えに載っているファイルの数と量
    pub files: usize,
    pub bytes: u64,
    /// 今回足した数と量
    pub added: usize,
    pub added_bytes: u64,
    /// 読み直した量
    pub checked_bytes: u64,
    /// 控えの側で壊れていて、取り直した数
    pub repaired: usize,
    /// サーバーの側で、ないか壊れているファイルの数
    pub broken: usize,
    /// 控えの側で壊れていて、直せなかったファイルと世代の数
    pub damaged: usize,
    /// 控えの側で、読めなくて確認できなかったファイルと世代の数。壊れているとは限らない
    pub unread: usize,
    /// いまより1日以上先の日付の控えがある。いまか、その控えを取ったときの、時計がおかしい
    pub clock: bool,
    /// 消した世代の数
    pub dropped: usize,
    /// 置き場所で使っている量
    pub total: u64,
    /// 最後に ok だった時刻
    pub last_ok: Option<String>,
}
impl Report {
    pub fn json(&self) -> String {
        let text = |s: &Option<String>| s.as_ref().map_or("null".into(), |s| format!("\"{s}\""));
        format!(
            r#"{{"event":"backup","ok":{},"saved":{},"error":{},"at":"{}","files":{},"bytes":{},"added":{},"addedBytes":{},"checkedBytes":{},"repaired":{},"broken":{},"damaged":{},"unread":{},"clock":{},"dropped":{},"total":{},"lastOk":{}}}"#,
            self.ok,
            self.saved,
            text(&self.error),
            iso(self.at),
            self.files,
            self.bytes,
            self.added,
            self.added_bytes,
            self.checked_bytes,
            self.repaired,
            self.broken,
            self.damaged,
            self.unread,
            self.clock,
            self.dropped,
            self.total,
            text(&self.last_ok)
        )
    }
}

/// データベースの写しと、それが使うファイル
struct Snapshot {
    db: Body,
    server: String,
    /// hash は、記録のないファイルでは分からない
    files: HashMap<Id, (u64, Option<Hash>)>,
}
const COPY: &str = ".copy";
fn clean(home: &Home<'_>, what: &str) -> Result<()> {
    ["", "-wal", "-shm", "-journal"].iter().try_for_each(|more| home.dir.remove(&home.name(&format!("{what}{more}")))).map_err(here)
}
/// 壊れていないかを調べ、1つのファイルだけで読める形にする
fn examine(raw: &Connection) -> Result<()> {
    raw.execute_batch("PRAGMA cache_size = -2048; PRAGMA journal_mode = DELETE;")?;
    let sound: String = raw.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    let version: i64 = raw.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != SCHEMA_VERSION {
        return failed("unsupported_database_version");
    }
    if sound != "ok" || raw.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return failed("database");
    }
    Ok(())
}
/// サーバーが動いていても、ある1つの時点の姿を写す
fn snapshot(home: &Home<'_>) -> Result<Snapshot> {
    clean(home, COPY)?;
    let path = home.beside(COPY);
    // ほかの利用者に読めない形で作る
    home.dir.write(&home.name(COPY), 0, &[]).map_err(here)?;
    let mut raw = Connection::open(&path)?;
    {
        // なければ作る、をしない
        let from = Connection::open_with_flags(home.db, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        // 読み始めた時点の姿が、写し終えるまで変わらない。その間も、サーバーは書ける
        from.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA cache_size = -2048; BEGIN;")?;
        from.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))?;
        let copying = Backup::new(&from, &mut raw)?;
        while copying.step(PAGES)? != StepResult::Done {
            // 進んでいることを伝える
            home.dir.size("").map_err(here)?;
        }
    }
    examine(&raw)?;
    let db = Db { raw };
    let Some(secret) = db.get("SELECT value FROM secret", [], |r| r.get::<_, String>(0))? else {
        return failed("never_started");
    };
    let mut files = HashMap::new();
    let mut add = |name: String, size: i64, hash: Option<String>| {
        if let (Some(id), Ok(size)) = (unhex(&name), u64::try_from(size)) {
            files.insert(id, (size, hash.and_then(|h| unhex(&h))));
        }
    };
    for (name, size, hash) in db.all("SELECT name, size, hash FROM files WHERE done = 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))? {
        add(name, size, hash);
    }
    for (name, size) in db.all("SELECT name, size FROM strays WHERE whole = 1 AND due = 0", [], |r| Ok((r.get(0)?, r.get(1)?)))? {
        add(name, size, None);
    }
    drop(db);
    let name = home.name(COPY);
    let size = home.dir.size(&name).map_err(here)?.unwrap_or_default();
    let hash = hash_of(home.dir, &name, size, DB_PART).map_err(here)?;
    Ok(Snapshot { db: Body { size, hash }, server: server_id(&secret), files })
}

pub fn backup(home: &Home<'_>, to: &dyn Shelf, rules: &Rules, outside: &dyn Outside) -> Report {
    let mut r = Report { at: outside.now(), ..Report::default() };
    if let Err(Failed(kind)) = take(home, to, rules, &mut r) {
        r.error = Some(kind);
    }
    let _ = clean(home, COPY);
    r.ok = r.saved && r.error.is_none() && r.broken == 0 && r.damaged == 0 && r.unread == 0;
    let last = home.name(".backup-ok");
    if r.ok {
        let _ = put(home.dir, &last, &format!("{}\n", iso(r.at)));
    }
    r.last_ok = last_ok(home);
    r
}
/// 最後に成功した時刻
pub fn last_ok(home: &Home<'_>) -> Option<String> {
    let name = home.name(".backup-ok");
    let size = home.dir.size(&name).ok()?.filter(|s| (1..=100).contains(s))?;
    let text = String::from_utf8(home.dir.read(&name, 0, usize::try_from(size).ok()?).ok()?).ok()?;
    text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-:.\n".contains(&b)).then(|| text.trim_end().into())
}

fn take(home: &Home<'_>, to: &dyn Shelf, rules: &Rules, r: &mut Report) -> Result<()> {
    let mark = read_mark(to)?;
    if mark.is_none() && (!rules.new || to.size(MARK).map_err(there)?.is_some()) {
        return failed("not_prepared");
    }
    let mut snap = snapshot(home)?;
    match mark {
        Some(mark) if mark != snap.server => return failed("other_server"),
        Some(_) => {}
        None => put(to, MARK, &format!("eiscloud-backup {}\n", snap.server)).map_err(there)?,
    }
    to.make_dir("files").map_err(there)?;
    let mut store = read_store(to)?;
    // 前に外した世代を、消す前にもう一度読む。合っていれば、読み違えだったので戻す
    let (mut back, mut hidden) = (false, 0);
    for name in store.top.iter().filter_map(|(file, _)| file.strip_suffix(".bad")) {
        match is_whole(to, &store.top, name, ".bad") {
            Ok(true) => {
                to.rename(&format!("{name}.bad"), &format!("{name}.list")).map_err(there)?;
                back = true;
            }
            Ok(false) => {}
            Err(_) => hidden += 1,
        }
    }
    if back {
        store = read_store(to)?;
    }
    r.clock = store.generations.iter().any(|g| g.at > r.at + DAY);
    r.damaged += store.damaged.len();
    r.unread += store.unread.len() + hidden;
    // 壊れた世代や読めない世代を見つけた回は、何も消さない。読み違えかもしれず、どのファイルを使うかも分からないので
    let mut careful = r.damaged + r.unread > 0;
    let mut shelf = Files::read(to)?;

    // 写しに載っているのに、サーバーにないもの。写しを取り直しても同じなら、壊れている
    let mut gone: HashSet<Id> = HashSet::new();
    let mut added: HashSet<Id> = HashSet::new();
    let needed = loop {
        let (needed, mut missing) = needed(home, &snap, &store);
        make_room(to, &mut store, &mut shelf, &needed, snap.db.size, rules, careful, r)?;
        let mut broken = HashSet::new();
        // 前の世代だけが使うものも、なくなっていれば取り直す
        let old = store.bodies.iter().filter(|(id, _)| !needed.contains_key(*id));
        let wanted = needed.iter().chain(old).filter(|(id, body)| shelf.whole.get(*id) != Some(&body.size));
        let wanted: Vec<(Id, Body)> = wanted.map(|(id, b)| (*id, *b)).collect();
        let mut lost = 0;
        for (id, body) in wanted {
            match copy(home.files, &in_whole(&id), to, &in_files(&id), &body, home.part).map_err(there)? {
                Copied::Done => {
                    shelf.whole.insert(id, body.size);
                    shelf.half.remove(&id);
                    if added.insert(id) {
                        r.added += 1;
                        r.added_bytes += body.size;
                    }
                }
                _ if !needed.contains_key(&id) => lost += 1,
                Copied::Gone => drop(missing.insert(id)),
                Copied::Broken | Copied::Unread => drop(broken.insert(id)),
            }
        }
        // 写したあとに、期限で消えたのかもしれない。写しを取り直して、まだ載っているかを見る
        if missing.iter().any(|id| !gone.contains(id)) {
            gone.extend(missing);
            snap = snapshot(home)?;
            continue;
        }
        r.damaged += lost;
        r.broken += missing.len() + broken.len();
        break needed;
    };

    // 前からあるファイルを、少しずつ順に読み直す
    let mut old: Vec<(Id, Body)> = needed
        .iter()
        .chain(&store.bodies)
        .map(|(id, b)| (*id, *b))
        .filter(|(id, b)| !added.contains(id) && shelf.whole.get(id) == Some(&b.size))
        .collect();
    old.sort_by_key(|(id, _)| *id);
    old.dedup_by_key(|(id, _)| *id);
    let from = store.generations.last().map_or([0; 16], |g| g.checked);
    let start = old.partition_point(|(id, _)| *id <= from);
    old.rotate_left(start);
    let enough = old.iter().map(|(_, b)| b.size).sum::<u64>() / RECHECK;
    let mut checked = from;
    for (id, body) in old {
        if checked != from && r.checked_bytes >= enough {
            break;
        }
        checked = id;
        r.checked_bytes += body.size;
        let (source, target) = (in_whole(&id), in_files(&id));
        if needed.contains_key(&id)
            && matches!(home.files.size(&source), Ok(Some(_)))
            && !is_same(home.files, &source, &body, home.part).unwrap_or(false)
        {
            // 読む間に期限で消えたのなら、壊れてはいない
            if matches!(home.files.size(&source), Ok(Some(_))) {
                r.broken += 1;
            }
        }
        match is_same(to, &target, &body, home.part) {
            Ok(true) => {}
            Err(_) => r.unread += 1,
            Ok(false) if matches!(copy(home.files, &source, to, &target, &body, home.part).map_err(there)?, Copied::Done) => {
                r.repaired += 1
            }
            Ok(false) => {
                r.damaged += 1;
                shelf.whole.remove(&id);
            }
        }
    }
    // 前の世代の写しも、順に読み直す。壊れていれば、1回分と数えない。
    // 1回に2つ見る。世代は1回に1つ増えるので、1つずつでは、新しいほうを追うだけで、古いほうへ戻れない
    let mut checked_db = store.generations.last().map_or(0, |g| g.checked_db);
    let next = store.generations.iter().position(|g| g.n > checked_db).unwrap_or(0);
    let mut bad: Vec<String> = Vec::new();
    for g in store.generations.iter().cycle().skip(next).take(store.generations.len().min(2)) {
        checked_db = g.n;
        r.checked_bytes += g.db.size;
        match is_same(to, &format!("{}.db", g.name), &g.db, DB_PART) {
            Ok(true) => {}
            Ok(false) => {
                bad.push(g.name.clone());
                r.damaged += 1;
                careful = true;
            }
            Err(_) => {
                r.unread += 1;
                careful = true;
            }
        }
    }

    // 一覧が分からない世代の番号とも、重ならないようにする
    let n = store.generations.last().map_or(0, |g| g.n) + 1 + (store.damaged.len() + store.unread.len()) as i64;
    let mut at = r.at;
    while store.top.iter().any(|(f, _)| f.starts_with(&name_of(at))) {
        at += 1000;
    }
    let name = name_of(at);
    match copy(home.dir, &home.name(COPY), to, &format!("{name}.db"), &snap.db, DB_PART).map_err(there)? {
        Copied::Done => {}
        _ => return failed("server:InvalidData"),
    }
    to.sync_dir("files").map_err(there)?;
    to.sync_dir("").map_err(there)?;
    let mut files: Vec<Id> = needed.iter().filter(|(id, b)| shelf.whole.get(*id) == Some(&b.size)).map(|(id, _)| *id).collect();
    files.sort_unstable();
    let lacking = snap.files.len() - files.len();
    let mut g = Generation { name, n, at: r.at, lacking, checked, checked_db, db: snap.db, files, size: 0 };
    let list = write_list(&g, &needed);
    put(to, &format!("{}.list", g.name), &list).map_err(there)?;
    g.size = g.db.size + list.len() as u64;
    r.saved = true;
    r.files = g.files.len();
    r.bytes = g.files.iter().filter_map(|id| needed.get(id)).map(|b| b.size).sum();
    store.generations.push(g);
    store.bodies.extend(needed);

    // 新しい世代ができたので、壊れた世代を外す。1度の読み違えでは外さない。消すのは次の回で、もう一度読んでから
    for name in store.damaged.iter().chain(&bad) {
        if is_whole(to, &store.top, name, ".list").unwrap_or(true) {
            continue;
        }
        to.rename(&format!("{name}.list"), &format!("{name}.bad")).map_err(there)?;
    }
    if !careful {
        for (file, _) in store.leftovers() {
            to.remove(&file).map_err(there)?;
        }
        let all: Vec<(i64, i64)> = store.generations.iter().map(|g| (g.n, g.at)).collect();
        let keep = kept(&all, rules.days, rules.weeks);
        drop_generations(to, &mut store, &mut shelf, |g| !keep.contains(&g.n), &HashMap::new(), r)?;
    }
    r.total = store.generations.iter().map(|g| g.size).sum::<u64>() + shelf.total();
    Ok(())
}

/// 控えの files/ に、いまあるもの
struct Files {
    whole: HashMap<Id, u64>,
    /// 書きかけ
    half: HashMap<Id, u64>,
}
impl Files {
    fn read(to: &dyn Shelf) -> Result<Files> {
        let mut out = Files { whole: HashMap::new(), half: HashMap::new() };
        for (name, size) in to.list("files").map_err(there)? {
            if let Some(id) = Some(&name).filter(|n| is_name(n)).and_then(|n| unhex(n)) {
                out.whole.insert(id, size);
            } else if let Some(id) = name.strip_suffix(".part").and_then(unhex) {
                out.half.insert(id, size);
            }
        }
        Ok(out)
    }
    fn total(&self) -> u64 {
        self.whole.values().chain(self.half.values()).sum()
    }
}
/// 写しに載っているファイル。2つ目は、サーバーにないもの
fn needed(home: &Home<'_>, snap: &Snapshot, store: &Store) -> (HashMap<Id, Body>, HashSet<Id>) {
    let (mut out, mut missing) = (HashMap::new(), HashSet::new());
    for (id, (size, hash)) in &snap.files {
        let known = || store.bodies.get(id).filter(|b| b.size == *size).map(|b| b.hash);
        // 記録のないファイルのハッシュは、ここで読んで決める
        match hash.or_else(known).map_or_else(|| hash_of(home.files, &in_whole(id), *size, home.part), Ok) {
            Ok(hash) => drop(out.insert(*id, Body { size: *size, hash })),
            Err(_) => drop(missing.insert(*id)),
        }
    }
    (out, missing)
}

/// 新しい控えが入るように、要るだけ古い世代を消す。入らないと分かったら、何も消さずに失敗にする
#[expect(clippy::too_many_arguments, reason = "置き場所の今の姿を、そのまま渡している")]
fn make_room(
    to: &dyn Shelf,
    store: &mut Store,
    shelf: &mut Files,
    needed: &HashMap<Id, Body>,
    db: u64,
    rules: &Rules,
    careful: bool,
    r: &mut Report,
) -> Result<()> {
    let coming: u64 = needed
        .iter()
        .filter(|(id, b)| shelf.whole.get(*id) != Some(&b.size))
        .map(|(id, b)| b.size.saturating_sub(shelf.half.get(id).copied().unwrap_or(0)))
        .sum::<u64>()
        + db
        + LINE * (needed.len() as u64 + 8);
    let total = store.top.iter().map(|(_, size)| size).sum::<u64>() + shelf.total();
    let free = to.free().map_err(there)?;
    let short = |freed: u64| total - freed + coming > rules.limit || free.is_some_and(|free| free + freed < coming);
    if !short(0) {
        return Ok(());
    }
    if careful {
        return failed("full");
    }
    // 残すほうが本当に戻せると分かってから、古いほうを消す
    let old = store.generations.len().saturating_sub(SAFE);
    for g in &store.generations[old..] {
        match is_same(to, &format!("{}.db", g.name), &g.db, DB_PART) {
            Ok(true) => continue,
            Ok(false) => r.damaged += 1,
            Err(_) => r.unread += 1,
        }
        return failed("full");
    }
    let leftovers = store.leftovers();
    // いくつかの世代が同じファイルを使うので、使う世代がなくなった分だけが空く
    let mut uses: HashMap<Id, usize> = HashMap::new();
    for id in needed.keys().chain(store.generations.iter().flat_map(|g| &g.files)) {
        *uses.entry(*id).or_default() += 1;
    }
    let mut freed: u64 = shelf.whole.iter().chain(&shelf.half).filter(|(id, _)| !uses.contains_key(*id)).map(|(_, size)| size).sum();
    freed += leftovers.iter().map(|(_, size)| size).sum::<u64>();
    let all: Vec<(i64, i64)> = store.generations.iter().map(|g| (g.n, g.at)).collect();
    let keep = kept(&all, rules.days, rules.weeks);
    let mut order: Vec<&Generation> = store.generations[..old].iter().collect();
    order.sort_by_key(|g| (keep.contains(&g.n), g.n));
    let mut dropping = HashSet::new();
    for g in order {
        if !short(freed) {
            break;
        }
        dropping.insert(g.n);
        freed += g.size;
        for id in &g.files {
            if let Some(n) = uses.get_mut(id) {
                *n -= 1;
                if *n == 0 {
                    freed += shelf.whole.get(id).copied().unwrap_or(0);
                }
            }
        }
    }
    if short(freed) {
        return failed("full");
    }
    for (file, _) in &leftovers {
        to.remove(file).map_err(there)?;
    }
    store.top.retain(|kept| !leftovers.contains(kept));
    drop_generations(to, store, shelf, |g| dropping.contains(&g.n), needed, r)
}
/// 世代と、残りの世代も needed も使わないファイルを消す。一覧から先に消すので、途中で止まっても、欠けた世代は残らない
fn drop_generations(
    to: &dyn Shelf,
    store: &mut Store,
    shelf: &mut Files,
    dropping: impl Fn(&Generation) -> bool,
    needed: &HashMap<Id, Body>,
    r: &mut Report,
) -> Result<()> {
    for g in store.generations.iter().filter(|g| dropping(g)) {
        for end in ["list", "db"] {
            let file = format!("{}.{end}", g.name);
            to.remove(&file).map_err(there)?;
            store.top.retain(|(f, _)| *f != file);
        }
        r.dropped += 1;
    }
    to.sync_dir("").map_err(there)?;
    store.generations.retain(|g| !dropping(g));
    let used: HashSet<Id> = store.generations.iter().flat_map(|g| g.files.iter().copied()).chain(needed.keys().copied()).collect();
    store.bodies.retain(|id, _| used.contains(id));
    for (all, end) in [(&mut shelf.whole, ""), (&mut shelf.half, ".part")] {
        let gone: Vec<Id> = all.keys().filter(|id| !used.contains(*id)).copied().collect();
        for id in gone {
            to.remove(&format!("{}{end}", in_files(&id))).map_err(there)?;
            all.remove(&id);
        }
    }
    Ok(())
}

// ---- 一覧と確認 ----

/// 1回分の控えの見出し
pub struct Entry {
    pub name: String,
    pub files: usize,
    /// 取ったときにサーバーの側で中身がなく、入っていないファイルの数
    pub lacking: usize,
    pub bytes: u64,
}
pub struct List {
    /// 新しい順
    pub all: Vec<Entry>,
    /// 一覧が壊れている世代の数
    pub damaged: usize,
    /// 一覧を読めなかった世代の数
    pub unread: usize,
}
pub fn list(to: &dyn Shelf) -> Result<List> {
    let store = read_store(to)?;
    let entry = |g: &Generation| Entry {
        name: g.name.clone(),
        files: g.files.len(),
        lacking: g.lacking,
        bytes: g.db.size + g.files.iter().filter_map(|id| store.bodies.get(id)).map(|b| b.size).sum::<u64>(),
    };
    Ok(List { all: store.generations.iter().rev().map(entry).collect(), damaged: store.damaged.len(), unread: store.unread.len() })
}
/// name を省くと、一番新しいもの。2つ目は、それより新しいかもしれないのに、壊れているか読めなくて選べなかった世代の数。
/// 何番目の世代かは一覧の中にしかなく、名前の日時は、時計がずれていたときのものかもしれないので、どれも数える
fn pick(store: Store, name: Option<&str>) -> Result<(Generation, usize, HashMap<Id, Body>)> {
    let Store { generations, damaged, unread, bodies, .. } = store;
    if name.is_some_and(|n| unread.iter().any(|u| u == n)) || (generations.is_empty() && !unread.is_empty()) {
        return failed("unread");
    }
    let found = generations.into_iter().rfind(|g| name.is_none_or(|n| n == g.name));
    found.map_or_else(
        || failed("no_backup"),
        |g| {
            let newer = if name.is_some() { 0 } else { damaged.len() + unread.len() };
            Ok((g, newer, bodies))
        },
    )
}
/// 確認の結果
pub struct Checked {
    pub name: String,
    pub newer: usize,
    pub files: usize,
    pub lacking: usize,
    pub bad_db: bool,
    /// ないか壊れているファイルの数
    pub bad: usize,
    /// 読めなかった数。データベースの写しも数える
    pub unread: usize,
}
/// 1回分を、全部読んで確認する。何も書かない
pub fn check(to: &dyn Shelf, name: Option<&str>, part: u64) -> Result<Checked> {
    let (g, newer, bodies) = pick(read_store(to)?, name)?;
    let mut out = Checked { newer, files: g.files.len(), lacking: g.lacking, bad_db: false, bad: 0, unread: 0, name: g.name };
    match is_same(to, &format!("{}.db", out.name), &g.db, DB_PART) {
        Ok(same) => out.bad_db = !same,
        Err(_) => out.unread += 1,
    }
    for id in &g.files {
        match bodies.get(id).map_or(Ok(false), |b| is_same(to, &in_files(id), b, part)) {
            Ok(same) => out.bad += usize::from(!same),
            Err(_) => out.unread += 1,
        }
    }
    Ok(out)
}

// ---- 戻す ----

const NEW: &str = ".new";
/// 戻した結果
pub struct Restored {
    pub name: String,
    /// これより新しいかもしれないのに、壊れているか読めなくて使えなかった世代の数
    pub newer: usize,
    pub files: usize,
    /// 控えになかったので、中身がないまま戻したファイルの数。控えを取ったときに、もうなかったものも数える
    pub lacking: usize,
    /// 前のデータがあれば、よけた先の名前の終わり
    pub before: Option<String>,
}
/// 戻す。サーバーが止まっていることは、呼ぶ側が確認しておく。
/// lacking なら、控えで壊れているファイルがあっても、中身がないまま戻す
pub fn restore(home: &Home<'_>, to: &dyn Shelf, name: Option<&str>, lacking: bool, outside: &dyn Outside) -> Result<Restored> {
    finish(home)?;
    let (g, newer, bodies) = pick(read_store(to)?, name)?;
    let stamp = {
        let mut at = outside.now();
        while home.dir.size(&home.name(&format!(".before-{}", name_of(at)))).map_err(here)?.is_some() {
            at += 1000;
        }
        name_of(at)
    };
    clean(home, NEW)?;
    match copy(to, &format!("{}.db", g.name), home.dir, &home.name(NEW), &g.db, DB_PART).map_err(here)? {
        Copied::Done => {}
        Copied::Unread => return failed("unread"),
        Copied::Gone | Copied::Broken => return failed("damaged_database"),
    }

    for dir in ["", "whole", "part"] {
        home.files.make_dir(dir).map_err(here)?;
    }
    let mut have: HashMap<Id, u64> = HashMap::new();
    for (name, size) in home.files.list("whole").map_err(here)? {
        if let Some(id) = unhex(&name) {
            have.insert(id, size);
        } else if let Some(id) = name.strip_suffix(".part").and_then(unhex::<16>).filter(|id| !g.files.contains(id)) {
            home.files.remove(&format!("{}.part", in_whole(&id))).map_err(here)?;
        }
    }
    let before = home.dir.size(&home.name("")).map_err(here)?.is_some();
    if before && !have.is_empty() {
        // 前のデータベースと組になる中身。同じ中身に名前を足すだけなので、場所は増えない
        let dir = format!("before-{stamp}");
        home.files.make_dir(&dir).map_err(here)?;
        for id in have.keys() {
            match home.files.link(&in_whole(id), &format!("{dir}/{}", hex(id))) {
                Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(here(e)),
                _ => {}
            }
        }
        home.files.sync_dir(&dir).map_err(here)?;
        home.files.sync_dir("").map_err(here)?;
    }
    let coming: u64 = g.files.iter().filter(|id| !have.contains_key(*id)).filter_map(|id| bodies.get(id)).map(|b| b.size).sum();
    if home.files.free().map_err(here)?.is_some_and(|free| free < coming) {
        return failed("server:StorageFull");
    }
    let mut bad = 0;
    for id in &g.files {
        let Some(body) = bodies.get(id) else { continue };
        let target = in_whole(id);
        if have.get(id) == Some(&body.size) && is_same(home.files, &target, body, home.part).unwrap_or(false) {
            continue;
        }
        match copy(to, &in_files(id), home.files, &target, body, home.part).map_err(here)? {
            Copied::Done => {}
            // 読めないだけのものを、ないことにして戻さない
            Copied::Unread => {
                clean(home, NEW)?;
                return failed("unread");
            }
            Copied::Gone | Copied::Broken => bad += 1,
        }
    }
    if bad > 0 && !lacking {
        clean(home, NEW)?;
        return failed("damaged_files");
    }
    home.files.sync_dir("whole").map_err(here)?;

    {
        let raw = Connection::open(home.beside(NEW))?;
        examine(&raw)?;
        let db = Db { raw };
        room::restored(&db, outside.now())?;
    }
    home.dir.sync(&home.name(NEW)).map_err(here)?;
    // ここで決まる。この前に止まれば「前のまま」、あとに止まれば、次に finish が続きをする
    home.dir.rename(&home.name(NEW), &home.name(&format!(".ready-{stamp}"))).map_err(here)?;
    home.dir.sync_dir("").map_err(here)?;
    finish(home)?;
    Ok(Restored {
        name: g.name,
        newer,
        files: g.files.len() + g.lacking,
        lacking: bad + g.lacking,
        before: before.then(|| format!(".before-{stamp}")),
    })
}
/// 戻すと決まったあとで、止まっているか
pub fn pending(home: &Home<'_>) -> Result<Option<String>> {
    let ready = home.name(".ready-");
    // はじめて使うフォルダは、まだない
    let list = home.dir.list("").or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(Vec::new()) } else { Err(e) }).map_err(here)?;
    Ok(list.iter().find_map(|(f, _)| f.strip_prefix(&ready).map(str::to_owned)))
}
/// 戻すと決まったあとで止まっていたら、続きをする。ほかにだれも使っていないときに呼ぶ
pub fn finish(home: &Home<'_>) -> Result<()> {
    let Some(stamp) = pending(home)? else { return Ok(()) };
    // 戻す前の -wal を残すと、戻したデータベースに書き足されてしまう。本体より先に移す
    for more in ["-wal", "-shm", ""] {
        if home.dir.size(&home.name(more)).map_err(here)?.is_some() {
            home.dir.rename(&home.name(more), &home.name(&format!(".before-{stamp}{more}"))).map_err(here)?;
        }
    }
    home.dir.sync_dir("").map_err(here)?;
    home.dir.rename(&home.name(&format!(".ready-{stamp}")), &home.name("")).map_err(here)?;
    home.dir.sync_dir("").map_err(here)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 毎日取ると_日ごとに7つと週ごとに4つが残る() {
        // 2030-01-01 は火曜日
        let start = 1_893_456_000_000;
        let mut all: Vec<(i64, i64)> = Vec::new();
        for day in 0..60 {
            for hour in [3, 15] {
                all.push((day * 2 + hour / 15, start + day * DAY + hour * DAY / 24));
                let keep = kept(&all, 7, 4);
                all.retain(|(n, _)| keep.contains(n));
            }
        }
        // 一番新しい2つは、同じ日でも残る
        let last = all.remove(all.len() - 2);
        assert_eq!(last.1, start + 59 * DAY + 3 * DAY / 24);
        let days: Vec<i64> = all.iter().map(|(_, at)| (at - start) / DAY).collect();
        // 日曜日は 5、12、… 。最後の週は、7日より前の一番新しい日
        assert_eq!(days, [33, 40, 47, 52, 53, 54, 55, 56, 57, 58, 59]);
        assert!(all.iter().all(|(_, at)| (at - start) % DAY == 15 * DAY / 24), "同じ日なら、新しいほう");
    }
    #[test]
    fn 一覧は_1文字でも違えば読まない() {
        let id = [7; 16];
        let bodies = HashMap::from([(id, Body { size: 3, hash: [9; 32] })]);
        let g = Generation {
            name: name_of(1_893_553_445_678),
            n: 6,
            at: 1_893_553_445_678,
            lacking: 2,
            checked: id,
            checked_db: 5,
            db: Body { size: 5, hash: [1; 32] },
            files: vec![id],
            size: 0,
        };
        assert_eq!(g.name, "20300102-030405");
        let text = write_list(&g, &bodies);
        let mut read = HashMap::new();
        let back = read_list(&g.name, &text, &mut read).unwrap();
        assert!(
            (back.n, back.lacking) == (6, 2)
                && back.at == g.at
                && back.checked == id
                && back.checked_db == 5
                && back.db == g.db
                && back.files == [id]
                && read == bodies
        );
        for n in 0..text.len() {
            assert!(read_list("x", &text[..n], &mut HashMap::new()).is_none());
            let mut bytes = text.clone().into_bytes();
            bytes[n] ^= 1;
            assert!(String::from_utf8(bytes).ok().and_then(|t| read_list("x", &t, &mut HashMap::new())).is_none(), "{n}");
        }
    }
}

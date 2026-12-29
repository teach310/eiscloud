//! 控えを取る、確認する、戻す。決まりは docs/design.md の「控え」にある

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};

use crate::crypto::{hex, server_id};
use crate::db::{self, Db, Outside, SCHEMA_VERSION};
use crate::json::push_string;
use crate::log::iso;
use crate::room;
use crate::seal::{self, EXTRA, Keys, Kind, Label};
use crate::shelf::{Guarded, MARK, Made, Odd, Shelf, made, made_file, odd};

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

/// 失敗の種類と、控えのフォルダに見慣れないもの（`strange`）があったのなら、それ。サーバーの中身や名前は入れない
#[derive(Debug, PartialEq, Eq)]
pub struct Failed(pub String, pub Option<Odd>);
impl Failed {
    pub fn new(kind: &str) -> Failed {
        Failed(kind.into(), None)
    }
}
impl From<db::Error> for Failed {
    fn from(e: db::Error) -> Failed {
        Failed(e.kind(), None)
    }
}
impl From<rusqlite::Error> for Failed {
    fn from(e: rusqlite::Error) -> Failed {
        db::Error::from(e).into()
    }
}
pub type Result<T> = std::result::Result<T, Failed>;
fn failed<T>(kind: &str) -> Result<T> {
    Err(Failed::new(kind))
}
/// 控えの置き場所での失敗
fn there(e: io::Error) -> Failed {
    match odd(&e) {
        Some(odd) => Failed("strange".into(), Some(odd.clone())),
        None => Failed(format!("backup:{:?}", e.kind()), None),
    }
}
/// 控えの置き場所を読めなかったとき。リンクなどがあったのなら、読めなかった数に入れて進まずに、そこでやめる
fn unread(e: io::Error) -> Result<()> {
    if odd(&e).is_some() { Err(there(e)) } else { Ok(()) }
}
/// サーバーの側での失敗
fn here(e: io::Error) -> Failed {
    // 戻すときは、読む側の控えで見つけたもの
    if odd(&e).is_some() {
        return there(e);
    }
    Failed(format!("server:{:?}", e.kind()), None)
}

/// 控えのフォルダを開く。コマンドのはじめに1回だけ呼び、終わりまで、返したものだけを使う。
/// data は、サーバーのデータのフォルダ。それと重なる場所は、控えのフォルダとして使わない
pub fn open(to: &Path, data: &[&Path], moved: Arc<AtomicU64>) -> Result<Guarded> {
    Guarded::open(to, data, moved).map_err(there)?.ok_or_else(|| Failed::new("backup_place"))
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
    fn whole(&self, id: &Id, body: Body) -> Place<'_> {
        Place::open(self.files, in_whole(id), self.part, body)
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
fn in_whole(id: &Id) -> String {
    format!("whole/{}", hex(id))
}

/// 部分ごとのハッシュを並べたもののハッシュ。files.rs の root と同じ
#[derive(Default)]
struct Root(Sha256);
impl Root {
    fn add(&mut self, part: &[u8]) {
        // 空のファイルには、部分が1つもない
        if !part.is_empty() {
            self.0.update(hex(&Sha256::digest(part)));
        }
    }
    fn done(self) -> Hash {
        self.0.finalize().into()
    }
}
/// 部分に分ける。空のものも、1つの部分にする
fn pieces(size: u64, part: u64) -> impl Iterator<Item = (u64, usize)> {
    (0..size.div_ceil(part).max(1)).map(move |n| (n, usize::try_from(part.min(size - n * part)).unwrap_or(0)))
}

/// 控えの置き場所と、その鍵
pub struct Vault<'a> {
    pub shelf: &'a dyn Shelf,
    pub keys: &'a Keys,
    /// ファイルの部分の大きさ
    pub part: u64,
}
impl Vault<'_> {
    /// データベースの写し。end は、書きかけなら .part まで
    fn db(&self, name: &str, body: &Body) -> Option<Place<'_>> {
        let label = Label { kind: Kind::Database, name: seal::padded(name)?, size: body.size, hash: body.hash };
        Some(Place { shelf: self.shelf, path: format!("{name}.db"), part: DB_PART, body: *body, seal: Some((self.keys, label)) })
    }
    fn file(&self, id: &Id, body: &Body) -> Place<'_> {
        let label = Label { kind: Kind::File, name: *id, size: body.size, hash: body.hash };
        Place { shelf: self.shelf, path: self.path(id), part: self.part, body: *body, seal: Some((self.keys, label)) }
    }
    /// 控えの中での、ファイルの場所。元の名前は分からない
    fn path(&self, id: &Id) -> String {
        format!("files/{}", hex(&self.keys.hidden(id)))
    }
    fn is_db(&self, name: &str, body: &Body) -> io::Result<bool> {
        self.db(name, body).map_or(Ok(false), |p| p.is_whole())
    }
}
/// 置いたときの大きさ
fn stored(size: u64, part: u64) -> u64 {
    size.saturating_add(size.div_ceil(part).max(1).saturating_mul(EXTRA))
}

/// 中身が分かっているものの、置き場所。控えの側なら、鍵で開け閉めする
struct Place<'a> {
    shelf: &'a dyn Shelf,
    path: String,
    part: u64,
    body: Body,
    seal: Option<(&'a Keys, Label)>,
}
impl<'a> Place<'a> {
    /// サーバーの側
    fn open(shelf: &'a dyn Shelf, path: String, part: u64, body: Body) -> Place<'a> {
        Place { shelf, path, part, body, seal: None }
    }
    fn half(&self) -> Place<'a> {
        Place { path: format!("{}.part", self.path), ..*self }
    }
    /// n 番目の部分の、始まりと、置いたときの長さ
    fn at(&self, n: u64, len: usize) -> (u64, usize) {
        let extra = if self.seal.is_some() { EXTRA } else { 0 };
        (n * (self.part + extra), len + extra as usize)
    }
    fn stored(&self) -> u64 {
        if self.seal.is_some() { stored(self.body.size, self.part) } else { self.body.size }
    }
    /// 鍵で開けなければ None。読めなければ Err
    fn read(&self, n: u64, len: usize) -> io::Result<Option<Vec<u8>>> {
        let (at, long) = self.at(n, len);
        let bytes = self.shelf.read(&self.path, at, long)?;
        Ok(match &self.seal {
            Some((keys, label)) => keys.open(label, n, bytes),
            None => Some(bytes),
        })
    }
    fn write(&self, n: u64, bytes: Vec<u8>) -> io::Result<()> {
        let (at, _) = self.at(n, bytes.len());
        match &self.seal {
            Some((keys, label)) => self.shelf.write(&self.path, at, &keys.seal(label, n, &bytes)),
            None => self.shelf.write(&self.path, at, &bytes),
        }
    }
    /// 言われたとおりの中身か。読めなければ Err。読めないだけのものを、壊れているとはみなさない
    fn is_whole(&self) -> io::Result<bool> {
        if self.shelf.size(&self.path)? != Some(self.stored()) {
            return Ok(false);
        }
        let mut root = Root::default();
        for (n, len) in pieces(self.body.size, self.part) {
            let Some(bytes) = self.read(n, len)? else { return Ok(false) };
            root.add(&bytes);
        }
        Ok(root.done() == self.body.hash)
    }
}
/// サーバーの側にあるファイルの中身のハッシュ。決められなければ、そのわけ
fn hash_here(home: &Home<'_>, id: &Id, size: u64) -> std::result::Result<Hash, Copied> {
    let path = in_whole(id);
    hash_of(home.files, &path, size, home.part).map_err(|e| Copied::failed(&e, home.files, &path, size))
}
/// サーバーの側にあるもののハッシュ
fn hash_of(shelf: &dyn Shelf, path: &str, size: u64, part: u64) -> io::Result<Hash> {
    let mut root = Root::default();
    for (n, len) in pieces(size, part) {
        root.add(&shelf.read(path, n * part, len)?);
    }
    Ok(root.done())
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
impl Copied {
    /// 元を読めなかったわけ。size は、あるはずの大きさ。「ない」とみなすのは、本当にないときだけ。
    /// 本当に短く切れているのなら、何度読んでも同じ。読めなかっただけのものとは分ける
    fn failed(e: &io::Error, shelf: &dyn Shelf, path: &str, size: u64) -> Copied {
        match e.kind() {
            ErrorKind::NotFound => Copied::Gone,
            ErrorKind::UnexpectedEof if matches!(shelf.size(path), Ok(Some(have)) if have < size) => Copied::Broken,
            _ => Copied::Unread,
        }
    }
}
/// 書きかけの名前に写し、読み直して確認してから、名前を変える。前の書きかけがあれば、続きから。
/// 良いものがもうある所へ、壊れたものを上書きすることはない。返す失敗は、書く側のものと、読む側にあったリンクなど
fn copy(from: &Place<'_>, to: &Place<'_>) -> io::Result<Copied> {
    let half = to.half();
    let (whole, _) = to.at(1, 0);
    let mut have = to.shelf.size(&half.path)?.filter(|have| *have <= to.stored()).map_or(0, |have| have / whole);
    if have == 0 {
        to.shelf.remove(&half.path)?;
    }
    loop {
        let mut root = Root::default();
        let mut spoiled = false;
        for (n, len) in pieces(to.body.size, to.part) {
            if n < have {
                // 別の回の書きかけなら、結び付けたハッシュが違うので開けない
                let Some(bytes) = half.read(n, len)? else {
                    spoiled = true;
                    break;
                };
                root.add(&bytes);
                continue;
            }
            match from.read(n, len) {
                Ok(Some(bytes)) => {
                    root.add(&bytes);
                    half.write(n, bytes)?;
                }
                Ok(None) => {
                    to.shelf.remove(&half.path)?;
                    return Ok(Copied::Broken);
                }
                Err(e) if odd(&e).is_some() => return Err(e),
                Err(e) => {
                    let why = Copied::failed(&e, from.shelf, &from.path, from.stored());
                    if !matches!(why, Copied::Gone) {
                        to.shelf.remove(&half.path)?;
                    }
                    return Ok(why);
                }
            }
        }
        if !spoiled && root.done() == to.body.hash {
            break;
        }
        to.shelf.remove(&half.path)?;
        if have == 0 {
            return Ok(Copied::Broken);
        }
        have = 0; // 書きかけのほうが壊れていた。はじめから
    }
    if !half.is_whole()? {
        to.shelf.remove(&half.path)?;
        return Err(ErrorKind::InvalidData.into());
    }
    to.shelf.rename(&half.path, &to.path)?;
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
    /// サーバーの目印
    server: String,
    /// 前からあるファイルを、ここまで読み直した
    checked: Id,
    /// 前の世代の写しを、ここまで読み直した（その世代の n）
    checked_db: i64,
    db: Body,
    files: Vec<Id>,
    /// 一覧と写しの、置いたときの大きさ
    size: u64,
}
/// 名前には、NTFS でも使える文字だけを使う
fn name_of(at: i64) -> String {
    iso(at)[..19].replace(['-', ':'], "").replace('T', "-")
}
fn write_list(g: &Generation, bodies: &HashMap<Id, Body>) -> String {
    let mut out = format!(
        "eiscloud-backup 1\nn {}\nat {}\nlacking {}\nserver {}\nchecked {} {}\ndb {} {}\n",
        g.n,
        g.at,
        g.lacking,
        g.server,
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
    let server = field("server")?.to_owned();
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
    let size = stored(db.size, DB_PART) + stored(text.len() as u64, DB_PART);
    Some(Generation { name: name.into(), n, at, lacking, server, checked, checked_db, size, db, files })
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
    /// いちばん上にある、控えが作る名前と、その大きさ。ほかの名前は、数えも消しもしない
    top: Vec<(String, u64)>,
}
impl Store {
    /// 上にあるもののうち、どの世代のものでもないもの。書きかけと、外した世代の残り
    fn leftovers(&self) -> Vec<(String, u64)> {
        let known: HashSet<String> = self.generations.iter().flat_map(|g| [format!("{}.list", g.name), format!("{}.db", g.name)]).collect();
        self.top.iter().filter(|(file, _)| !known.contains(file)).cloned().collect()
    }
}
/// 一覧を読む。中身が違うか、写しがなければ None。読めなければ Err
fn read_generation(
    to: &Vault<'_>,
    top: &[(String, u64)],
    name: &str,
    end: &str,
    bodies: &mut HashMap<Id, Body>,
) -> io::Result<Option<Generation>> {
    let size_of = |file: String| top.iter().find(|(f, _)| *f == file).map(|(_, size)| *size);
    let Some(placed) = size_of(format!("{name}{end}")) else { return Ok(None) };
    let size = placed.saturating_sub(placed.div_ceil(DB_PART + EXTRA) * EXTRA);
    let Some(label) = Label::plain(Kind::List, name, size).filter(|_| stored(size, DB_PART) == placed) else { return Ok(None) };
    let mut text = Vec::new();
    for (n, len) in pieces(size, DB_PART) {
        let bytes = to.shelf.read(&format!("{name}{end}"), n * (DB_PART + EXTRA), len + EXTRA as usize)?;
        let Some(bytes) = to.keys.open(&label, n, bytes) else { return Ok(None) };
        text.extend(bytes);
    }
    let read = String::from_utf8(text).ok().and_then(|text| read_list(name, &text, bodies));
    Ok(read.filter(|g| size_of(format!("{name}.db")) == Some(stored(g.db.size, DB_PART))))
}
fn seal_list(keys: &Keys, name: &str, text: &str) -> Option<Vec<u8>> {
    let label = Label::plain(Kind::List, name, text.len() as u64)?;
    Some(text.as_bytes().chunks(DB_PART as usize).enumerate().flat_map(|(n, part)| keys.seal(&label, n as u64, part)).collect())
}
/// 一覧も写しも、合っているか
fn is_whole(to: &Vault<'_>, top: &[(String, u64)], name: &str, end: &str) -> io::Result<bool> {
    let g = read_generation(to, top, name, end, &mut HashMap::new())?;
    g.map_or(Ok(false), |g| to.is_db(name, &g.db))
}
/// 開けた世代だけを generations に入れる。server が分かっていれば、別のサーバーの世代は壊れたものとして扱う
fn read_store(to: &Vault<'_>, server: Option<&str>) -> Result<Store> {
    let mut top = to.shelf.list("").map_err(there)?;
    top.retain(|(file, _)| made(file).is_some());
    top.sort();
    let mut out = Store { generations: Vec::new(), damaged: Vec::new(), unread: Vec::new(), bodies: HashMap::new(), top };
    for name in out.top.iter().filter_map(|(file, _)| file.strip_suffix(".list")) {
        match read_generation(to, &out.top, name, ".list", &mut out.bodies) {
            Ok(Some(g)) if server.is_none_or(|s| s == g.server) => out.generations.push(g),
            Ok(_) => out.damaged.push(name.into()),
            Err(e) => {
                unread(e)?;
                out.unread.push(name.into());
            }
        }
    }
    out.generations.sort_by_key(|g| (g.n, g.at));
    Ok(out)
}

/// フォルダの印
#[derive(PartialEq, Eq)]
enum Mark {
    None,
    Damaged,
    /// 違う鍵の控えの場所
    Other,
    /// この鍵で作った印。中身は、サーバーの目印
    Ours(String),
}
fn write_mark(keys: &Keys, server: &str) -> Option<String> {
    let label = Label::plain(Kind::Mark, MARK, server.len() as u64)?;
    let body = format!("eiscloud-backup 1\nkey {}\nserver {}\n", hex(&keys.id), hex(&keys.seal(&label, 0, server.as_bytes())));
    Some(format!("{body}end {}\n", hex(&Sha256::digest(&body))))
}
fn read_mark(to: &Vault<'_>) -> io::Result<Mark> {
    let Some(size) = to.shelf.size(MARK)? else { return Ok(Mark::None) };
    let bytes = to.shelf.read(MARK, 0, usize::try_from(size.min(1000)).unwrap_or(0))?;
    let read = || {
        let text = String::from_utf8(bytes).ok()?;
        let (body, end) = text.split_at(text.rfind("end ")?);
        if end.strip_prefix("end ")?.strip_suffix('\n')? != hex(&Sha256::digest(body)) {
            return None;
        }
        let (key, server) = body.strip_prefix("eiscloud-backup 1\nkey ")?.strip_suffix('\n')?.split_once("\nserver ")?;
        if key != hex(&to.keys.id) {
            return Some(Mark::Other);
        }
        let sealed: Vec<u8> =
            (0..server.len()).step_by(2).map(|n| u8::from_str_radix(server.get(n..n + 2)?, 16).ok()).collect::<Option<_>>()?;
        let label = Label::plain(Kind::Mark, MARK, (sealed.len() as u64).checked_sub(EXTRA)?)?;
        String::from_utf8(to.keys.open(&label, 0, sealed)?).ok().map(Mark::Ours)
    };
    Ok(read().unwrap_or(Mark::Damaged))
}
/// 確認する側と戻す側が、控えを開ける。2つ目は、印がこの鍵のもので、壊れていないか。
/// 印が壊れていても、どれかの一覧が開ければ、鍵は合っている
fn open_store(to: &Vault<'_>) -> Result<(Store, bool)> {
    let mark = match read_mark(to) {
        Err(e) if odd(&e).is_some() => return Err(there(e)),
        mark => mark,
    };
    let server = if let Ok(Mark::Ours(server)) = &mark { Some(server.as_str()) } else { None };
    let store = read_store(to, server)?;
    let found = !store.generations.is_empty();
    match mark {
        Ok(Mark::Ours(_)) => {}
        _ if found => return Ok((store, false)),
        Err(_) => return failed("unread"),
        Ok(Mark::Other) => return failed("other_key"),
        // 何もない場所
        Ok(Mark::None) if store.damaged.is_empty() && store.unread.is_empty() => {}
        // 鍵が違うのか、控えが壊れているのか、決められない
        Ok(_) => return failed("damaged_mark"),
    }
    Ok((store, true))
}
/// 小さなものを、読み直して確認してから置く
fn put(to: &dyn Shelf, path: &str, bytes: &[u8]) -> io::Result<()> {
    let half = format!("{path}.part");
    to.remove(&half)?;
    to.write(&half, 0, bytes)?;
    if to.read(&half, 0, bytes.len())? != bytes {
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
    /// error が strange のとき、何がどこにあったか
    pub strange: Option<Odd>,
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
    /// 人が写して保存した鍵で、控えを開けると確認した時刻。まだなら None
    pub key_checked: Option<String>,
}
impl Report {
    pub fn fail(&mut self, Failed(kind, strange): Failed) {
        (self.error, self.strange) = (Some(kind), strange);
    }
    pub fn json(&self) -> String {
        let text = |s: &Option<String>| s.as_ref().map_or("null".into(), |s| format!("\"{s}\""));
        format!(
            r#"{{"event":"backup","ok":{},"saved":{},"error":{},"strange":{},"at":"{}","files":{},"bytes":{},"added":{},"addedBytes":{},"checkedBytes":{},"repaired":{},"broken":{},"damaged":{},"unread":{},"clock":{},"dropped":{},"total":{},"lastOk":{},"keyChecked":{}}}"#,
            self.ok,
            self.saved,
            text(&self.error),
            strange_json(self.strange.as_ref()),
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
            text(&self.last_ok),
            text(&self.key_checked)
        )
    }
}

/// 見慣れないものの、JSON での書き方
pub fn strange_json(odd: Option<&Odd>) -> String {
    odd.map_or("null".into(), |odd| {
        let mut out = format!(r#"{{"kind":"{}","path":"#, odd.kind);
        push_string(&mut out, &odd.path);
        out + "}"
    })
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

pub fn backup(home: &Home<'_>, to: &Vault<'_>, rules: &Rules, outside: &dyn Outside) -> Report {
    let mut r = Report { at: outside.now(), ..Report::default() };
    if let Err(why) = take(home, to, rules, &mut r) {
        r.fail(why);
    }
    let _ = clean(home, COPY);
    // 取っている間に、控えのフォルダの名前が変えられたか、別のものに替えられた。控えは、はじめに開いたほうにできていて、
    // 指定された場所にはない。道の文字は比べるだけで、開き直さない
    if r.saved {
        match to.shelf.in_place() {
            Ok(true) => {}
            Ok(false) => (r.saved, r.error, r.strange) = (false, Some("moved".into()), None),
            Err(e) => r.fail(there(e)),
        }
    }
    r.ok = r.saved && r.error.is_none() && r.broken == 0 && r.damaged == 0 && r.unread == 0;
    let last = home.name(".backup-ok");
    if r.ok {
        let _ = put(home.dir, &last, format!("{}\n", iso(r.at)).as_bytes());
    }
    r.last_ok = last_ok(home);
    r.key_checked = key_checked(home, to.keys);
    r
}
/// データベースの横に残した、短い記録
fn note(home: &Home<'_>, more: &str) -> Option<String> {
    let name = home.name(more);
    let size = home.dir.size(&name).ok()?.filter(|s| (1..=100).contains(s))?;
    let text = String::from_utf8(home.dir.read(&name, 0, usize::try_from(size).ok()?).ok()?).ok()?;
    text.bytes().all(|b| b.is_ascii_alphanumeric() || b" -:.\n".contains(&b)).then(|| text.trim_end().into())
}
/// 最後に成功した時刻
pub fn last_ok(home: &Home<'_>) -> Option<String> {
    note(home, ".backup-ok")
}
const KEY_OK: &str = ".backup-key-ok";
/// 人が写して保存した鍵で、控えを開けると最後に確認した時刻。鍵を替えたら、確認し直すまで None
pub fn key_checked(home: &Home<'_>, keys: &Keys) -> Option<String> {
    note(home, KEY_OK)?.strip_prefix(&hex(&keys.id))?.strip_prefix(' ').map(str::to_owned)
}
/// 確認できたことを残す
pub fn key_is_ok(home: &Home<'_>, keys: &Keys, now: i64) -> Result<()> {
    put(home.dir, &home.name(KEY_OK), format!("{} {}\n", hex(&keys.id), iso(now)).as_bytes()).map_err(here)
}

fn take(home: &Home<'_>, vault: &Vault<'_>, rules: &Rules, r: &mut Report) -> Result<()> {
    let to = vault.shelf;
    let mark = read_mark(vault).map_err(there)?;
    match mark {
        Mark::Other => return failed("other_key"),
        Mark::Damaged => return failed("damaged_mark"),
        Mark::None if !rules.new => return failed("not_prepared"),
        // 印だけがなくなった場所かもしれない。違う鍵の控えと混ぜない
        Mark::None if to.list("").map_err(there)?.iter().any(|(file, _)| made(file).is_some_and(|(_, kind)| kind != Made::Half)) => {
            return failed("damaged_mark");
        }
        _ => {}
    }
    let mut snap = snapshot(home)?;
    match mark {
        Mark::Ours(server) if server != snap.server => return failed("other_server"),
        Mark::Ours(_) => {}
        _ => {
            let Some(text) = write_mark(vault.keys, &snap.server) else { return failed("mark") };
            put(to, MARK, text.as_bytes()).map_err(there)?;
        }
    }
    to.make_dir("files").map_err(there)?;
    let mut store = read_store(vault, Some(&snap.server))?;
    // 前に外した世代を、消す前にもう一度読む。合っていれば、読み違えだったので戻す
    let (mut back, mut hidden) = (false, 0);
    for name in store.top.iter().filter_map(|(file, _)| file.strip_suffix(".bad")) {
        match is_whole(vault, &store.top, name, ".bad") {
            Ok(true) => {
                to.rename(&format!("{name}.bad"), &format!("{name}.list")).map_err(there)?;
                back = true;
            }
            Ok(false) => {}
            Err(e) => {
                unread(e)?;
                hidden += 1;
            }
        }
    }
    if back {
        store = read_store(vault, Some(&snap.server))?;
    }
    r.clock = store.generations.iter().any(|g| g.at > r.at + DAY);
    r.damaged += store.damaged.len();
    r.unread += store.unread.len() + hidden;
    // 壊れた世代や読めない世代を見つけた回は、何も消さない。読み違えかもしれず、どのファイルを使うかも分からないので
    let mut careful = r.damaged + r.unread > 0;
    let mut shelf = Files::read(vault)?;

    // 写しに載っているのに、サーバーにないもの。写しを取り直しても同じなら、なくなっている
    let mut gone: HashSet<Id> = HashSet::new();
    let mut added: HashSet<Id> = HashSet::new();
    let needed = loop {
        let (needed, mut bad) = needed(home, &snap, &store);
        make_room(vault, &mut store, &mut shelf, &needed, snap.db.size, rules, careful, r)?;
        // 前の世代だけが使うものも、なくなっていれば取り直す
        let old = store.bodies.iter().filter(|(id, _)| !needed.contains_key(*id));
        let wanted = needed.iter().chain(old).filter(|(id, body)| !shelf.has(id, body));
        let wanted: Vec<(Id, Body)> = wanted.map(|(id, b)| (*id, *b)).collect();
        let mut lost = 0;
        for (id, body) in wanted {
            match copy(&home.whole(&id, body), &vault.file(&id, &body)).map_err(there)? {
                Copied::Done => {
                    shelf.add(&id, &body);
                    if added.insert(id) {
                        r.added += 1;
                        r.added_bytes += body.size;
                    }
                }
                _ if !needed.contains_key(&id) => lost += 1,
                why => drop(bad.insert(id, why)),
            }
        }
        // 写したあとに、期限で消えたのかもしれない。写しを取り直して、まだ載っているかを見る
        let missing = || bad.iter().filter(|(_, why)| matches!(why, Copied::Gone)).map(|(id, _)| *id);
        if missing().any(|id| !gone.contains(&id)) {
            gone.extend(missing());
            snap = snapshot(home)?;
            continue;
        }
        r.damaged += lost;
        // 読めないだけのものを、壊れているとも、なくなったとも数えない
        let unread = bad.values().filter(|why| matches!(why, Copied::Unread)).count();
        r.unread += unread;
        r.broken += bad.len() - unread;
        break needed;
    };

    // 前からあるファイルを、少しずつ順に読み直す
    let mut old: Vec<(Id, Body)> =
        needed.iter().chain(&store.bodies).map(|(id, b)| (*id, *b)).filter(|(id, b)| !added.contains(id) && shelf.has(id, b)).collect();
    old.sort_by_key(|(id, _)| *id);
    old.dedup_by_key(|(id, _)| *id);
    // 控えにあるのに、一番新しい世代に載っていないものは、前の回に取り直せなかったもの（か、途中で切れた回に写したもの）。
    // 順番とは別に、はじめに読み直す。大きさだけでは、壊れているのか分からないため
    let listed: HashSet<Id> = store.generations.last().map_or_else(HashSet::new, |g| g.files.iter().copied().collect());
    let (again, mut old): (Vec<_>, Vec<_>) = old.into_iter().partition(|(id, _)| needed.contains_key(id) && !listed.contains(id));
    let from = store.generations.last().map_or([0; 16], |g| g.checked);
    let start = old.partition_point(|(id, _)| *id <= from);
    old.rotate_left(start);
    let enough = old.iter().map(|(_, b)| b.size).sum::<u64>() / RECHECK;
    let mut checked = from;
    // 前の回の分は、順番の量に数えない。何度も取り直せないものがあっても、ほかの読み直しは進む
    let mut turned = 0;
    for (turn, (id, body)) in again.into_iter().map(|f| (false, f)).chain(old.into_iter().map(|f| (true, f))) {
        if turn {
            if checked != from && turned >= enough {
                break;
            }
            checked = id;
            turned += body.size;
        }
        r.checked_bytes += body.size;
        let (source, target) = (home.whole(&id, body), vault.file(&id, &body));
        if needed.contains_key(&id) {
            let same = source.is_whole();
            // 期限で消えたのなら、壊れてはいない
            match same.and_then(|same| Ok(same || home.files.size(&source.path)?.is_none())) {
                Ok(true) => {}
                Ok(false) => r.broken += 1,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(_) => r.unread += 1,
            }
        }
        match target.is_whole() {
            Ok(true) => {}
            Err(e) => {
                unread(e)?;
                r.unread += 1;
                // 前の回に取り直せなかったものは、確認できるまで、世代に載せない
                if !turn {
                    shelf.lose(&id);
                }
            }
            Ok(false) if matches!(copy(&source, &target).map_err(there)?, Copied::Done) => r.repaired += 1,
            Ok(false) => {
                r.damaged += 1;
                shelf.lose(&id);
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
        match vault.is_db(&g.name, &g.db) {
            Ok(true) => {}
            Ok(false) => {
                bad.push(g.name.clone());
                r.damaged += 1;
                careful = true;
            }
            Err(e) => {
                unread(e)?;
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
    let Some(target) = vault.db(&name, &snap.db).filter(|p| made(&p.path).is_some()) else { return failed("clock") };
    match copy(&Place::open(home.dir, home.name(COPY), DB_PART, snap.db), &target).map_err(there)? {
        Copied::Done => {}
        _ => return failed("server:InvalidData"),
    }
    to.sync_dir("files").map_err(there)?;
    to.sync_dir("").map_err(there)?;
    let mut files: Vec<Id> = needed.iter().filter(|(id, b)| shelf.has(id, b)).map(|(id, _)| *id).collect();
    files.sort_unstable();
    let lacking = snap.files.len() - files.len();
    let mut g = Generation { name, n, at: r.at, lacking, server: snap.server, checked, checked_db, db: snap.db, files, size: 0 };
    let Some(list) = seal_list(vault.keys, &g.name, &write_list(&g, &needed)) else { return failed("clock") };
    put(to, &format!("{}.list", g.name), &list).map_err(there)?;
    g.size = stored(g.db.size, DB_PART) + list.len() as u64;
    r.saved = true;
    r.files = g.files.len();
    r.bytes = g.files.iter().filter_map(|id| needed.get(id)).map(|b| b.size).sum();
    store.generations.push(g);
    store.bodies.extend(needed);

    // 新しい世代ができたので、壊れた世代を外す。1度の読み違えでは外さない。消すのは次の回で、もう一度読んでから
    for name in store.damaged.iter().chain(&bad) {
        match is_whole(vault, &store.top, name, ".list") {
            Ok(false) => {}
            Ok(true) => continue,
            Err(e) => {
                unread(e)?;
                continue;
            }
        }
        to.rename(&format!("{name}.list"), &format!("{name}.bad")).map_err(there)?;
    }
    if !careful {
        for (file, _) in store.leftovers() {
            to.remove(&file).map_err(there)?;
        }
        let all: Vec<(i64, i64)> = store.generations.iter().map(|g| (g.n, g.at)).collect();
        let keep = kept(&all, rules.days, rules.weeks);
        drop_generations(vault, &mut store, &mut shelf, |g| !keep.contains(&g.n), &HashMap::new(), r)?;
    }
    r.total = store.generations.iter().map(|g| g.size).sum::<u64>() + shelf.total();
    Ok(())
}

/// 控えの files/ に、いまあるもの。どれも、控えの中での名前と、置いてある大きさ
struct Files<'a> {
    vault: &'a Vault<'a>,
    whole: HashMap<Id, u64>,
    /// 書きかけ
    half: HashMap<Id, u64>,
}
impl<'a> Files<'a> {
    fn read(vault: &'a Vault<'a>) -> Result<Files<'a>> {
        let mut out = Files { vault, whole: HashMap::new(), half: HashMap::new() };
        for (name, size) in vault.shelf.list("files").map_err(there)? {
            let Some((name, half)) = made_file(&name) else { continue };
            if let Some(name) = unhex(name) {
                if half { &mut out.half } else { &mut out.whole }.insert(name, size);
            }
        }
        Ok(out)
    }
    fn has(&self, id: &Id, body: &Body) -> bool {
        self.whole.get(&self.vault.keys.hidden(id)) == Some(&stored(body.size, self.vault.part))
    }
    fn add(&mut self, id: &Id, body: &Body) {
        let name = self.vault.keys.hidden(id);
        self.whole.insert(name, stored(body.size, self.vault.part));
        self.half.remove(&name);
    }
    fn lose(&mut self, id: &Id) {
        self.whole.remove(&self.vault.keys.hidden(id));
    }
    fn total(&self) -> u64 {
        self.whole.values().chain(self.half.values()).sum()
    }
}
/// 写しに載っているファイル。2つ目は、ハッシュの記録がなく、サーバーの側からも決められないものと、そのわけ
fn needed(home: &Home<'_>, snap: &Snapshot, store: &Store) -> (HashMap<Id, Body>, HashMap<Id, Copied>) {
    let (mut out, mut bad) = (HashMap::new(), HashMap::new());
    for (id, (size, hash)) in &snap.files {
        let known = || store.bodies.get(id).filter(|b| b.size == *size).map(|b| b.hash);
        // 記録のないファイルのハッシュは、ここで読んで決める
        match hash.or_else(known).map_or_else(|| hash_here(home, id, *size), Ok) {
            Ok(hash) => drop(out.insert(*id, Body { size: *size, hash })),
            Err(why) => drop(bad.insert(*id, why)),
        }
    }
    (out, bad)
}

/// 新しい控えが入るように、要るだけ古い世代を消す。入らないと分かったら、何も消さずに失敗にする
#[expect(clippy::too_many_arguments, reason = "置き場所の今の姿を、そのまま渡している")]
fn make_room(
    vault: &Vault<'_>,
    store: &mut Store,
    shelf: &mut Files<'_>,
    needed: &HashMap<Id, Body>,
    db: u64,
    rules: &Rules,
    careful: bool,
    r: &mut Report,
) -> Result<()> {
    let to = vault.shelf;
    let hidden = |id: &Id| vault.keys.hidden(id);
    let coming: u64 = needed
        .iter()
        .filter(|(id, b)| !shelf.has(id, b))
        .map(|(id, b)| stored(b.size, vault.part).saturating_sub(shelf.half.get(&hidden(id)).copied().unwrap_or(0)))
        .sum::<u64>()
        + stored(db, DB_PART)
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
        match vault.is_db(&g.name, &g.db) {
            Ok(true) => continue,
            Ok(false) => r.damaged += 1,
            Err(e) => {
                unread(e)?;
                r.unread += 1;
            }
        }
        return failed("full");
    }
    let leftovers = store.leftovers();
    // いくつかの世代が同じファイルを使うので、使う世代がなくなった分だけが空く
    let mut uses: HashMap<Id, usize> = HashMap::new();
    for id in needed.keys().chain(store.generations.iter().flat_map(|g| &g.files)) {
        *uses.entry(hidden(id)).or_default() += 1;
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
        for name in g.files.iter().map(hidden) {
            if let Some(n) = uses.get_mut(&name) {
                *n -= 1;
                if *n == 0 {
                    freed += shelf.whole.get(&name).copied().unwrap_or(0);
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
    drop_generations(vault, store, shelf, |g| dropping.contains(&g.n), needed, r)
}
/// 世代と、残りの世代も needed も使わないファイルを消す。一覧から先に消すので、途中で止まっても、欠けた世代は残らない
fn drop_generations(
    vault: &Vault<'_>,
    store: &mut Store,
    shelf: &mut Files<'_>,
    dropping: impl Fn(&Generation) -> bool,
    needed: &HashMap<Id, Body>,
    r: &mut Report,
) -> Result<()> {
    let to = vault.shelf;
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
    let used: HashSet<Id> = used.iter().map(|id| vault.keys.hidden(id)).collect();
    for (all, end) in [(&mut shelf.whole, ""), (&mut shelf.half, ".part")] {
        let gone: Vec<Id> = all.keys().filter(|name| !used.contains(*name)).copied().collect();
        for name in gone {
            to.remove(&format!("files/{}{end}", hex(&name))).map_err(there)?;
            all.remove(&name);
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
    /// フォルダの印が壊れているか、ない
    pub bad_mark: bool,
}
pub fn list(to: &Vault<'_>) -> Result<List> {
    let (store, mark) = open_store(to)?;
    let entry = |g: &Generation| Entry {
        name: g.name.clone(),
        files: g.files.len(),
        lacking: g.lacking,
        bytes: g.db.size + g.files.iter().filter_map(|id| store.bodies.get(id)).map(|b| b.size).sum::<u64>(),
    };
    Ok(List {
        all: store.generations.iter().rev().map(entry).collect(),
        damaged: store.damaged.len(),
        unread: store.unread.len(),
        bad_mark: !mark,
    })
}
/// 選んだ世代と、選ばなかったもののこと
struct Picked {
    g: Generation,
    /// 選んだものより新しいかもしれないのに、壊れているか読めなくて選べなかった世代の数。
    /// 何番目の世代かは一覧の中にしかなく、名前の日時は、時計がずれていたときのものかもしれないので、どれも数える
    newer: usize,
    /// 取った順では前なのに、日時は選んだものよりあとの世代。いくつかあれば、日時が一番あとのもの
    later: Option<String>,
    bodies: HashMap<Id, Body>,
}
/// name を省くと、取った順で一番新しいもの
fn pick(store: Store, name: Option<&str>) -> Result<Picked> {
    let Store { generations, damaged, unread, bodies, .. } = store;
    if name.is_some_and(|n| unread.iter().any(|u| u == n)) || (generations.is_empty() && !unread.is_empty()) {
        return failed("unread");
    }
    if generations.is_empty() && !damaged.is_empty() || name.is_some_and(|n| damaged.iter().any(|d| d == n)) {
        return failed("damaged_list");
    }
    let last = generations.iter().max_by_key(|g| g.at).map(|g| (g.at, g.name.clone()));
    let Some(g) = generations.into_iter().rfind(|g| name.is_none_or(|n| n == g.name)) else { return failed("no_backup") };
    let newer = if name.is_some() { 0 } else { damaged.len() + unread.len() };
    let later = last.filter(|(at, _)| name.is_none() && *at > g.at).map(|(_, name)| name);
    Ok(Picked { g, newer, later, bodies })
}
/// 確認の結果
pub struct Checked {
    pub name: String,
    pub newer: usize,
    /// 日時は選んだものよりあとの、別の世代
    pub later: Option<String>,
    pub files: usize,
    pub lacking: usize,
    pub bad_db: bool,
    /// ないか壊れているファイルの数
    pub bad: usize,
    /// 読めなかった数。データベースの写しも数える
    pub unread: usize,
    /// フォルダの印が壊れているか、ない
    pub bad_mark: bool,
}
/// 1回分を、読んで確認する。何も書かない。files でなければ、一覧とデータベースの写しだけを見る
pub fn check(to: &Vault<'_>, name: Option<&str>, files: bool) -> Result<Checked> {
    let (store, mark) = open_store(to)?;
    let Picked { g, newer, later, bodies } = pick(store, name)?;
    let mut out =
        Checked { newer, later, files: g.files.len(), lacking: g.lacking, bad_db: false, bad: 0, unread: 0, bad_mark: !mark, name: g.name };
    match to.is_db(&out.name, &g.db) {
        Ok(same) => out.bad_db = !same,
        Err(e) => {
            unread(e)?;
            out.unread += 1;
        }
    }
    for id in g.files.iter().filter(|_| files) {
        match bodies.get(id).map_or(Ok(false), |b| to.file(id, b).is_whole()) {
            Ok(same) => out.bad += usize::from(!same),
            Err(e) => {
                unread(e)?;
                out.unread += 1;
            }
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
    /// 日時は選んだものよりあとの、別の世代
    pub later: Option<String>,
    pub files: usize,
    /// 控えになかったので、中身がないまま戻したファイルの数。控えを取ったときに、もうなかったものも数える
    pub lacking: usize,
    /// 前のデータがあれば、よけた先の名前の終わり
    pub before: Option<String>,
}
/// 戻す。サーバーが止まっていることは、呼ぶ側が確認しておく。
/// lacking なら、控えで壊れているファイルがあっても、中身がないまま戻す
pub fn restore(home: &Home<'_>, to: &Vault<'_>, name: Option<&str>, lacking: bool, outside: &dyn Outside) -> Result<Restored> {
    finish(home)?;
    let Picked { g, newer, later, bodies } = pick(open_store(to)?.0, name)?;
    let stamp = {
        let mut at = outside.now();
        while home.dir.size(&home.name(&format!(".before-{}", name_of(at)))).map_err(here)?.is_some() {
            at += 1000;
        }
        name_of(at)
    };
    clean(home, NEW)?;
    let Some(source) = to.db(&g.name, &g.db) else { return failed("damaged_database") };
    match copy(&source, &Place::open(home.dir, home.name(NEW), DB_PART, g.db)).map_err(here)? {
        Copied::Done => {}
        Copied::Unread => return failed("unread"),
        Copied::Gone | Copied::Broken => return failed("damaged_database"),
    }

    for dir in ["", "whole", "part"] {
        home.files.make_dir(dir).map_err(here)?;
    }
    let mut have: HashMap<Id, u64> = HashMap::new();
    for (name, size) in home.files.list("whole").map_err(here)? {
        let Some((stem, half)) = made_file(&name) else { continue };
        let Some(id) = unhex(stem) else { continue };
        if !half {
            have.insert(id, size);
        } else if !g.files.contains(&id) {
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
        let target = home.whole(id, *body);
        if have.get(id) == Some(&body.size) && target.is_whole().unwrap_or(false) {
            continue;
        }
        match copy(&to.file(id, body), &target).map_err(here)? {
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
        later,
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
            server: "s".into(),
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

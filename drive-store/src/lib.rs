//! eisdrive の手元の記録。控え、「これからすること」、質問の状態、`old/` に残したものを、SQLite に残す。
//! 決まりは docs/eisdrive.md の「手元の記録」にある。
//!
//! 読み戻せないものがあれば、そこだけ抜かさず、全体をエラーにする（「控えがない」になると、判断が変わる）。
//! 壊れていても、新しい版のものでも、消したり作り直したりしない。

#![forbid(unsafe_code)]

mod codec;
mod error;
mod gate;
mod rows;

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

use eisdrive::Id;
use eisdrive::gate::{Gate, Known};
use eisdrive::off::{Off, Stage};
use eisdrive::state::{Row, Rows};
use eisdrive_disk::write::{Journal, Old, Record};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, TransactionBehavior, params};

pub use error::{Error, Result};

/// 記録の形の番号。形（`schema.sql`、`codec.rs`）を変えたら上げて、前の形から移す
pub const VERSION: i64 = 2;
/// n 番目は、版 n の記録を版 n+1 にする文。新しく作るときは、順に全部
const SCHEMA: [&str; VERSION as usize] = [include_str!("schema.sql"), include_str!("off.sql")];
const DB: &str = "drive.db";
const LOCK: &str = "drive.lock";

/// そろえる2つのフォルダ
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Area {
    /// 「自分だけ」
    Mine,
    /// 「家族」
    Family,
}

/// フォルダの様子
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Folder {
    /// そろえるフォルダがあるディスクの番号と、フォルダの番号
    pub device: u64,
    pub ino: u64,
    /// この端末の番号（`.eisdrive/id` に書くもの）
    pub terminal: u64,
    /// 控えを進めた回数
    pub count: u64,
}

/// `old/` に残したもの
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Left {
    pub old: Old,
    /// どの件のものか
    pub id: Option<Id>,
    /// 残した時刻
    pub at: i64,
    /// 出てくる前にあった道（そろえるフォルダから）
    pub was: String,
    /// 本人のものかもしれないので、フォルダに戻すのを待っている。
    /// そうでないものは、控えにあった中身そのままで、時間がたったら片づける
    pub restore: bool,
}

/// [`Space::apply`] で、まとめて書くもの。消すほうを先にする
#[derive(Default, Debug)]
pub struct Change<'a> {
    /// 控えから消す行
    pub remove: &'a [Id],
    /// 控えに足すか、替える行
    pub put: &'a [(Id, Row)],
    /// 前に保存したものと比べて、変わった所だけを書く
    pub gate: Option<&'a Gate>,
    /// `old/` の一覧から外す名前
    pub forget_old: &'a [String],
    /// `old/` の一覧に足すか、替える
    pub old: &'a [Left],
    /// オフの記録。段階があれば足すか替える。None なら外す（オンに戻す）
    pub off: &'a [(Id, Option<Stage>)],
    /// 済んだ記録の番号（[`Journal::done`] と同じ）
    pub done: &'a [u64],
}

pub struct Store {
    // 上から順に片付く。DB を閉じてから、ロックを外す
    db: Connection,
    _lock: Lock,
    /// [`Store::before_write`]
    hook: Option<Box<dyn Fn()>>,
}

/// 2つ目を断るためのロック。[`Drop`] で外す
struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // 閉じるだけだと、同じときに別のスレッドが起こしたプロセスに写った分が、少しの間残る
        let _ = self.0.unlock();
    }
}

impl Store {
    /// `dir` の中の記録を開く。なければ作る。ほかの利用者には読めない形にする
    pub fn open(dir: &Path) -> Result<Store> {
        private_dir(dir)?;
        let lock = private_file(&dir.join(LOCK))?.0;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::InUse),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        // ここから先で返るときは、あとに作った `db` が先に閉じる
        let lock = Lock(lock);
        let path = dir.join(DB);
        // SQLite が開く前に閉じる。同じファイルをどこかで閉じると、SQLite のロックが外れる
        let (file, made) = private_file(&path)?;
        drop(file);
        if made {
            // 電源が切れても、フォルダごとなくならないように
            sync_dir(dir)?;
            sync_parent(dir)?;
        }
        let db = Connection::open(path)?;
        // 使わないと決めるまで、閉じるときにも書かない
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        db.execute_batch("PRAGMA cache_size = -256; PRAGMA foreign_keys = ON;")?;
        db.set_prepared_statement_cache_capacity(48);
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > VERSION {
            return Err(Error::Newer);
        }
        let tables: i64 = db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
        if version < 0 || (version == 0) != (tables == 0) {
            return Err(Error::Corrupt);
        }
        if version > 0 {
            check(&db, version)?;
        }
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
        db.execute_batch("PRAGMA journal_mode = WAL")?;
        // FULL と fullfsync: 「書けた」と返す前に、ディスクへ書き切る。Mac では、頼まないとディスクの中のメモリに残る
        db.execute_batch(
            "PRAGMA synchronous = FULL; PRAGMA fullfsync = ON; PRAGMA checkpoint_fullfsync = ON;
             PRAGMA journal_size_limit = 4194304;",
        )?;
        let store = Store { db, _lock: lock, hook: None };
        if version < VERSION {
            // 1回で。途中で落ちたら、前の版のまま残る
            store.tx(|db| upgrade(db, version))?;
        }
        Ok(store)
    }

    /// 記録に書く直前に、毎回呼ぶものを決める。試験で、そこで落ちたことにするために使う
    pub fn before_write(&mut self, hook: Box<dyn Fn()>) {
        self.hook = Some(hook);
    }

    /// 記録を読むためにためた控え（SQLite のページと、準備した SQL 文）を捨てる。次に読むときは、ディスクから読み直す。
    /// 中身は変わらないので、できなくても何もしない
    pub fn release_memory(&self) {
        self.db.flush_prepared_statement_cache();
        let _ = self.db.execute_batch("PRAGMA shrink_memory");
    }

    fn writing(&self) {
        if let Some(hook) = &self.hook {
            hook();
        }
    }

    /// 片方のフォルダだけを扱う口
    pub fn space(&self, area: Area) -> Space<'_> {
        let space = match area {
            Area::Mine => 0,
            Area::Family => 1,
        };
        Space { store: self, space }
    }

    /// 質問の番号を、2つのフォルダで重ねない。どちらかの `Gate` を考える（[`Gate::weigh`]）前に呼ぶ。
    /// 考えたあとは、もう片方を考える前と、質問を画面に出す前に、保存する
    pub fn number(&self, gate: &mut Gate) -> Result<()> {
        let mut stmt = self.db.prepare_cached("SELECT last FROM spaces")?;
        for last in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            gate.last = gate.last.max(last? as u64);
        }
        Ok(())
    }

    /// 途中で失敗したら、全部なかったことになる
    fn tx<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        // 途中で返ると、変数がなくなるときに、なかったことになる
        let open = rusqlite::Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let out = work(&self.db)?;
        open.commit()?;
        Ok(out)
    }
}

/// 片方のフォルダの記録
#[derive(Clone, Copy)]
pub struct Space<'a> {
    store: &'a Store,
    space: i64,
}

impl<'a> Space<'a> {
    /// まだ決めていなければ None
    pub fn folder(&self) -> Result<Option<Folder>> {
        let found = self.store.db.query_row("SELECT device, ino, terminal, count FROM spaces WHERE space = ?", [self.space], |r| {
            Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, i64>(3)?))
        })?;
        match found {
            (Some(device), Some(ino), Some(terminal), count) => {
                Ok(Some(Folder { device: device as u64, ino: ino as u64, terminal: terminal as u64, count: count as u64 }))
            }
            (None, None, None, _) => Ok(None),
            _ => Err(Error::Corrupt),
        }
    }

    /// そろえるフォルダの番号を残す。端末の番号は、はじめてのときだけ `random` にして、あとは変えない。
    /// オフは残して、段階を「外している途中」に戻す（新しいフォルダには、外れるものがまだあるかもしれない）
    pub fn adopt(&self, device: u64, ino: u64, random: u64) -> Result<Folder> {
        self.store.writing();
        self.store.tx(|db| {
            db.execute(
                "UPDATE spaces SET device = ?2, ino = ?3, terminal = ifnull(terminal, ?4) WHERE space = ?1",
                params![self.space, device as i64, ino as i64, random as i64],
            )?;
            db.execute("UPDATE offs SET stage = ?2 WHERE space = ?1", [self.space, rows::stage_code(Stage::Removing)])?;
            Ok(())
        })?;
        self.folder()?.ok_or(Error::Corrupt)
    }

    /// フォルダを見るときに渡すもの（[`eisdrive::gate::health`]）。まだ決めていなければ None
    pub fn known(&self) -> Result<Option<Known>> {
        let Some(f) = self.folder()? else { return Ok(None) };
        let rows = self.store.db.query_row("SELECT EXISTS (SELECT 1 FROM rows WHERE space = ?)", [self.space], |r| r.get(0))?;
        Ok(Some(Known { device: f.device, ino: f.ino, mark: (f.terminal, f.count), rows }))
    }

    /// 控えを進めた回数を1つ増やして返す。見直し1回につき1回、`Writer::mark` で `.eisdrive/id` を先に進めてから呼ぶ
    pub fn advance(&self) -> Result<u64> {
        self.store.writing();
        self.store.tx(|db| {
            let count: i64 = db.query_row("SELECT count FROM spaces WHERE space = ?", [self.space], |r| r.get(0))?;
            let next = (count as u64).wrapping_add(1);
            db.execute("UPDATE spaces SET count = ?2 WHERE space = ?1", [self.space, next as i64])?;
            Ok(next)
        })
    }

    /// 控え。全部の行
    pub fn rows(&self) -> Result<Rows> {
        rows::read(&self.store.db, self.space)
    }

    pub fn gate(&self) -> Result<Gate> {
        self.store.tx(|db| gate::read(db, self.space))
    }

    /// `old/` に残したもの。残した順
    pub fn olds(&self) -> Result<Vec<Left>> {
        rows::olds(&self.store.db, self.space)
    }

    /// オフのフォルダと、その段階。読めなければエラー（「オフなし」にはしない）
    pub fn off(&self) -> Result<Off> {
        rows::off(&self.store.db, self.space)
    }

    /// まとめて書く。途中で失敗したら、1つも残らない
    pub fn apply(&self, change: &Change<'_>) -> Result<()> {
        self.store.writing();
        self.store.tx(|db| {
            for id in change.remove {
                rows::remove(db, self.space, id)?;
            }
            for (id, row) in change.put {
                rows::put(db, self.space, id, row)?;
            }
            if let Some(gate) = change.gate {
                gate::write(db, self.space, gate)?;
            }
            for name in change.forget_old {
                db.prepare_cached("DELETE FROM olds WHERE space = ? AND name = ?")?.execute(params![self.space, name])?;
            }
            for left in change.old {
                rows::put_old(db, self.space, left)?;
            }
            for (id, stage) in change.off {
                rows::put_off(db, self.space, id, *stage)?;
            }
            for &no in change.done {
                done(db, self.space, no)?;
            }
            Ok(())
        })
    }

    /// 控えを空にする（フォルダか控えが古い時点に戻ったとき）。質問と答えも消す。
    /// 「これからすること」、`old/` の一覧、オフの記録、質問の番号、まだ伝えていない答え、端末の番号は残す
    pub fn clear(&self) -> Result<()> {
        self.store.writing();
        self.store.tx(|db| {
            // question_ids は、questions と一緒に消える
            for table in ["rows", "questions", "answers", "passed", "since"] {
                db.execute(&format!("DELETE FROM {table} WHERE space = ?"), [self.space])?;
            }
            db.execute("UPDATE spaces SET holding = NULL WHERE space = ?", [self.space])?;
            Ok(())
        })
    }

    /// `Writer` に渡す「これからすること」の記録
    pub fn journal(&self) -> Records<'a> {
        Records(*self)
    }
}

/// [`Space::journal`]
pub struct Records<'a>(Space<'a>);

fn done(db: &Connection, space: i64, no: u64) -> Result<()> {
    db.prepare_cached("DELETE FROM records WHERE space = ? AND no = ?")?.execute([space, no as i64])?;
    Ok(())
}

impl Records<'_> {
    fn add(&self, record: &Record) -> Result<u64> {
        let Space { store, space } = self.0;
        let step = codec::step(&record.step)?;
        store.writing();
        store.tx(|db| {
            db.prepare_cached("INSERT INTO records (space, note, step) VALUES (?, ?, ?)")?.execute(params![space, record.note, step])?;
            Ok(db.last_insert_rowid() as u64)
        })
    }

    fn all(&self) -> Result<Vec<(u64, Record)>> {
        let Space { store, space } = self.0;
        let mut stmt = store.db.prepare_cached("SELECT no, note, step FROM records WHERE space = ? ORDER BY no")?;
        let mut rows = stmt.query([space])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let step = codec::read_step(&r.get::<_, Vec<u8>>(2)?)?;
            out.push((r.get::<_, i64>(0)? as u64, Record { note: r.get(1)?, step }));
        }
        Ok(out)
    }
}

impl Journal for Records<'_> {
    fn put(&mut self, record: &Record) -> io::Result<u64> {
        Ok(self.add(record)?)
    }
    fn done(&mut self, no: u64) -> io::Result<()> {
        self.0.store.writing();
        let Space { store, space } = self.0;
        Ok(store.tx(|db| done(db, space, no))?)
    }
    fn open(&self) -> io::Result<Vec<(u64, Record)>> {
        Ok(self.all()?)
    }
}

/// 版 `from` の記録を、いまの版にする。まとめて1回で書くところで呼ぶ
fn upgrade(db: &Connection, from: i64) -> Result<()> {
    for sql in &SCHEMA[from as usize..] {
        db.execute_batch(sql)?;
    }
    db.execute_batch(&format!("PRAGMA user_version = {VERSION}"))?;
    Ok(())
}

/// 前に作った記録が、その版の決まりの形のままか。何も書かない
fn check(db: &Connection, version: i64) -> Result<()> {
    if db.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))? != "ok" {
        return Err(Error::Corrupt);
    }
    // テーブルの過不足、キーの違い、余分なトリガは、作った文を比べれば分かる
    let fresh = Connection::open_in_memory()?;
    for sql in &SCHEMA[..version as usize] {
        fresh.execute_batch(sql)?;
    }
    if schema(db)? != schema(&fresh)? {
        return Err(Error::Corrupt);
    }
    let mut stmt = db.prepare("SELECT space FROM spaces ORDER BY space")?;
    let spaces = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
    if spaces != [0, 1] || db.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(Error::Corrupt);
    }
    Ok(())
}

type Object = (String, String, String, Option<String>);

fn schema(db: &Connection) -> Result<Vec<Object>> {
    let mut stmt = db.prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name")?;
    let found = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    Ok(found.collect::<rusqlite::Result<_>>()?)
}

/// 本人だけのフォルダにする。なければ作る
fn private_dir(dir: &Path) -> io::Result<()> {
    let mut how = fs::DirBuilder::new();
    how.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut how, 0o700);
    how.create(dir)?;
    #[cfg(unix)]
    fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(())
}

/// 本人だけのファイルにする。なければ作る。返すのは、開いたものと、いま作ったか
fn private_file(path: &Path) -> io::Result<(File, bool)> {
    let mut how = OpenOptions::new();
    how.read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    let (file, made) = match how.clone().create_new(true).open(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (how.open(path)?, false),
        file => (file?, true),
    };
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok((file, made))
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}
/// フォルダを、ファイルのようには開けない
#[cfg(not(unix))]
fn sync_dir(_: &Path) -> io::Result<()> {
    Ok(())
}

/// 親のフォルダは、こちらのものとは限らない。読めなくて書き切れないのは、失敗にしない
fn sync_parent(dir: &Path) -> io::Result<()> {
    let Some(parent) = dir.parent() else { return Ok(()) };
    let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
    match sync_dir(parent) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(()),
        done => done,
    }
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod tests {
    use super::*;
    use eisdrive_disk::write::Step;

    /// 取り消しに失敗して、トランザクションが残った形。その中で書くと、成功に見えて、落ちると消える
    #[test]
    fn nothing_succeeds_inside_a_leftover_transaction() {
        let temp = common::Temp::new();
        let store = Store::open(temp.path()).unwrap();
        let space = store.space(Area::Mine);
        let record = Record { note: "n".into(), step: Step::MakeDir { to: "d".into() } };
        let no = space.journal().put(&record).unwrap();
        store.db.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(space.adopt(1, 2, 3).is_err());
        assert!(space.journal().put(&record).is_err());
        assert!(space.journal().done(no).is_err());
        assert_eq!(space.folder().unwrap(), None);
        assert_eq!(space.journal().open().unwrap(), [(no, record)]);
    }

    /// 上げる途中でできなくなったら、前の版のまま
    #[test]
    fn a_half_done_upgrade_leaves_the_old_version() {
        let temp = common::Temp::new();
        let db = Connection::open(temp.join(DB)).unwrap();
        db.execute_batch(&format!("{} PRAGMA user_version = 1", SCHEMA[0])).unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        upgrade(&db, 1).unwrap();
        // 書き終わる前に落ちた形
        drop(db);
        let db = Connection::open(temp.join(DB)).unwrap();
        check(&db, 1).unwrap();
        assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        drop(db);
        assert!(Store::open(temp.path()).unwrap().space(Area::Mine).off().unwrap().is_empty());
    }
}

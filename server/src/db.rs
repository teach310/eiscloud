//! SQLite の薄い包み。文の使い回しと、入れ子にしないトランザクションだけを足す

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{Connection, OptionalExtension, Params, Row};

use crate::log;

pub const SCHEMA_VERSION: i64 = 3;
const SCHEMA: &str = include_str!("schema.sql");

/// message には預かったデータの切れ端が入ることがあるので、ログには `kind()` だけを書く
#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    /// SQL に渡せない値が来た
    Unbindable,
    /// 知らない形のデータベース
    Version,
    /// ファイルの読み書き
    Disk(std::io::ErrorKind),
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Disk(e.kind())
    }
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Error {
        Error::Sqlite(e)
    }
}
impl Error {
    pub fn kind(&self) -> String {
        match self {
            Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)) => format!("sqlite:{:?}", e.code),
            Error::Sqlite(_) => "sqlite".into(),
            Error::Unbindable => "unbindable".into(),
            Error::Version => "unsupported_database_version".into(),
            Error::Disk(kind) => format!("disk:{kind:?}"),
        }
    }
}
pub type Result<T> = std::result::Result<T, Error>;

/// 時刻（ミリ秒）、乱数、ディスクの空きの出どころ。試験で、種から同じ ID と鍵を作るためなどに差し替える
pub trait Outside: Send {
    fn now(&self) -> i64;
    fn random(&self, out: &mut [u8]);
    /// その場所に、あと何バイト書けるか。分からなければ 0
    fn free(&self, dir: &Path) -> i64;
}
/// ふだん使う、本物の時計と乱数
pub struct Real;
impl Outside for Real {
    fn now(&self) -> i64 {
        let past = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        i64::try_from(past.as_millis()).unwrap_or(i64::MAX)
    }
    fn random(&self, out: &mut [u8]) {
        // 乱数が取れないまま、弱い鍵を配らない。この1回だけが失敗になる
        getrandom::fill(out).expect("random");
    }
    fn free(&self, dir: &Path) -> i64 {
        // 調べられない間は、受け取るたびにここを通る。ログは、調べられなくなったときに1回だけ
        static FAILING: AtomicBool = AtomicBool::new(false);
        match rustix::fs::statvfs(dir) {
            Ok(s) => {
                FAILING.store(false, Ordering::Relaxed);
                i64::try_from(s.f_bavail.saturating_mul(s.f_frsize)).unwrap_or(i64::MAX)
            }
            Err(e) => {
                if !FAILING.swap(true, Ordering::Relaxed) {
                    log::error(&format!("free:{}", Error::from(std::io::Error::from(e)).kind()));
                }
                0
            }
        }
    }
}

pub struct Db {
    pub raw: Connection,
}

impl Db {
    pub fn open(path: &str) -> Result<Db> {
        if path != ":memory:" {
            // 作るときだけ、ほかの利用者に読めない形にする。-wal と -shm は、SQLite が同じ形にそろえる。
            // 前からあるファイルは、開かない。POSIX のロックは、同じプロセスがそのファイルを1度でも閉じると全部外れるので、
            // もう開いているつなぎが、ロックを失う。ほかの失敗は、すぐ下で SQLite が理由を返す
            let _ = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path);
        }
        let raw = Connection::open(path)?;
        raw.set_prepared_statement_cache_capacity(64);
        // FULL: 「受け取った」と返す前にディスクへ書き切る。強制終了や停電でも残る
        raw.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             PRAGMA secure_delete = ON;
             PRAGMA cache_size = -8192;",
        )?;
        let db = Db { raw };
        db.tx(|| {
            let version: i64 = db.raw.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version == 0 {
                db.raw.execute_batch(&format!("{SCHEMA} PRAGMA user_version = {SCHEMA_VERSION};"))?;
            } else if version != SCHEMA_VERSION {
                return Err(Error::Version);
            }
            Ok(())
        })?;
        Ok(db)
    }
    /// 読むだけの、もう1つのつなぎ。書く側が長いトランザクションの途中でも、待たずに、その前の姿が読める。
    /// 先に open で開いておく。書く側より先に閉じる
    pub fn open_reader(path: &str) -> Result<Db> {
        let raw = Connection::open(path)?;
        raw.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA cache_size = -256; PRAGMA query_only = ON;")?;
        Ok(Db { raw })
    }

    pub fn get<T>(&self, sql: &str, args: impl Params, row: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>) -> Result<Option<T>> {
        Ok(self.raw.prepare_cached(sql)?.query_row(args, row).optional()?)
    }
    pub fn all<T>(&self, sql: &str, args: impl Params, row: impl FnMut(&Row<'_>) -> rusqlite::Result<T>) -> Result<Vec<T>> {
        let mut stmt = self.raw.prepare_cached(sql)?;
        let rows = stmt.query_map(args, row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn has(&self, sql: &str, args: impl Params) -> Result<bool> {
        Ok(self.raw.prepare_cached(sql)?.exists(args)?)
    }
    pub fn run(&self, sql: &str, args: impl Params) -> Result<usize> {
        Ok(self.raw.prepare_cached(sql)?.execute(args)?)
    }

    /// 途中で失敗しても、panic しても、なかったことにする
    pub fn tx<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        struct Undo<'a>(&'a Connection);
        impl Drop for Undo<'_> {
            fn drop(&mut self) {
                if !self.0.is_autocommit() {
                    let _ = self.0.execute_batch("ROLLBACK");
                }
            }
        }
        self.raw.execute_batch("BEGIN IMMEDIATE")?;
        let _undo = Undo(&self.raw);
        let out = work()?;
        self.raw.execute_batch("COMMIT")?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// このプロセスが、そのファイルに持っているロックの数
    fn locks(path: &Path) -> usize {
        let inode = format!(":{}", std::fs::metadata(path).unwrap().ino());
        let own = std::process::id().to_string();
        let all = std::fs::read_to_string("/proc/locks").unwrap();
        all.lines()
            .filter(|l| {
                let words: Vec<&str> = l.split_whitespace().collect();
                words.contains(&own.as_str()) && words.iter().any(|w| w.ends_with(&inode))
            })
            .count()
    }

    #[test]
    fn 同じプロセスでもう一度開いても_前のつなぎのロックは外れない() {
        let dir = std::env::temp_dir().join(format!("eiscloud-lock-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("a.db");
        let name = path.to_str().unwrap();
        let first = Db::open(name).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let reader = Db::open_reader(name).unwrap();
        assert!(reader.has("SELECT 1 FROM sqlite_master", []).unwrap());
        let before = locks(&path);
        assert!(before > 0);
        let second = Db::open(name).unwrap();
        assert_eq!(locks(&path), before);
        drop(second);
        drop(reader);
        assert_eq!(locks(&path), before);
        drop(first);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

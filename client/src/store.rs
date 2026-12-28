//! 手元の記録。途中で落ちても、トランザクションの前か後のどちらかになる

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, Params, Row, TransactionBehavior};

use crate::bodies::Bodies;
use crate::error::{Code, Result};
use crate::json::{Raw, push_string};
use crate::wire::Account;

/// 記録の形の番号。形を変えたら上げて、前の形から移す
pub const VERSION: i64 = 1;
const SCHEMA: &str = include_str!("schema.sql");
/// 全部消すときの表。残りは、これらの行と一緒に消える
const TABLES: [&str; 7] = ["meta", "groups", "items", "outbox", "held", "files", "hashes"];

/// 手元の記録。同じ記録を、2つの [`crate::Cloud`] で使ってもよい
pub struct Store {
    pub raw: Connection,
    pub(crate) bodies: Bodies,
}

impl Store {
    /// フォルダの中の記録を開く。なければ作る。ほかの利用者には読めない形にする
    pub fn open(dir: &Path) -> Result<Store> {
        // 登録の鍵を置く。-wal と -shm は、SQLite がこのファイルと同じ権限で作る
        private(dir, "cloud.db").map_err(|_| Code::Local)?;
        Store::with(Connection::open(dir.join("cloud.db"))?, dir.join("bodies"))
    }
    /// 記録を端末に残さない。ファイルの中身だけは、bodies に置く
    pub fn in_memory(bodies: PathBuf) -> Result<Store> {
        Store::with(Connection::open_in_memory()?, bodies)
    }
    fn with(raw: Connection, bodies: PathBuf) -> Result<Store> {
        raw.set_prepared_statement_cache_capacity(96);
        raw.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA cache_size = -2048; PRAGMA foreign_keys = ON;")?;
        // 新しい版のアプリが作った記録なら、何も書かずに断る。WAL に変えるのも、確認したあと
        let version = |raw: &Connection| raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
        if version(&raw)? > VERSION {
            return Err(Code::NewerStore.into());
        }
        // FULL と fullfsync: 「書けた」と返す前に、ディスクへ書き切る。Mac では、頼まないとディスクの中のメモリに残る
        raw.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA fullfsync = ON; PRAGMA checkpoint_fullfsync = ON;
             PRAGMA secure_delete = ON; PRAGMA journal_size_limit = 4194304;",
        )?;
        let store = Store { raw, bodies: Bodies::new(bodies) };
        store.tx(|tx| match version(&tx.0.raw)? {
            0 => Ok(tx.0.raw.execute_batch(&format!("{SCHEMA} PRAGMA user_version = {VERSION};"))?),
            VERSION => Ok(()),
            _ => Err(Code::NewerStore.into()),
        })?;
        Ok(store)
    }

    /// 追記用のファイル（-wal）に残っている、消したものの前の姿を捨てる。
    /// 別の接続が読んでいる最中ならできないが、次に閉じたときに消える
    pub(crate) fn forget_log(&self) {
        let _ = self.raw.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }

    /// 途中で失敗したら全部なかったことになる、ひとまとまりの読み書き。work の中では待てない
    pub fn tx<T>(&self, work: impl FnOnce(&Tx<'_>) -> Result<T>) -> Result<T> {
        self.run(TransactionBehavior::Immediate, work)
    }
    /// 読むだけのひとまとまり。ある1つの時点の姿が見える
    pub fn read<T>(&self, work: impl FnOnce(&Tx<'_>) -> Result<T>) -> Result<T> {
        self.run(TransactionBehavior::Deferred, work)
    }
    fn run<T>(&self, kind: TransactionBehavior, work: impl FnOnce(&Tx<'_>) -> Result<T>) -> Result<T> {
        // 途中で返ると、変数がなくなるときに、なかったことになる
        let open = rusqlite::Transaction::new_unchecked(&self.raw, kind)?;
        let out = work(&Tx(self))?;
        open.commit()?;
        Ok(out)
    }
}

/// 本人だけのフォルダの中の、本人だけのファイルを、読み書きできるように開く。なければ作る。前からあるものも、本人だけのものに直す
#[cfg(unix)]
pub(crate) fn private(dir: &Path, name: &str) -> std::io::Result<File> {
    use std::fs::{DirBuilder, set_permissions};
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    set_permissions(dir, PermissionsExt::from_mode(0o700))?;
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(dir.join(name))?;
    file.set_permissions(PermissionsExt::from_mode(0o600))?;
    Ok(file)
}
/// 権限の仕組みが違う OS では、置き場所のフォルダの決まりに任せる。使う側が、本人だけのフォルダを渡す
#[cfg(not(unix))]
pub(crate) fn private(dir: &Path, name: &str) -> std::io::Result<File> {
    std::fs::create_dir_all(dir)?;
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(name))
}

/// トランザクションの中での読み書き
pub struct Tx<'a>(&'a Store);

impl Tx<'_> {
    pub(crate) fn get<T>(&self, sql: &str, args: impl Params, row: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>) -> Result<Option<T>> {
        Ok(self.0.raw.prepare_cached(sql)?.query_row(args, row).optional()?)
    }
    pub(crate) fn all<T>(&self, sql: &str, args: impl Params, row: impl FnMut(&Row<'_>) -> rusqlite::Result<T>) -> Result<Vec<T>> {
        let mut stmt = self.0.raw.prepare_cached(sql)?;
        let rows = stmt.query_map(args, row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    /// 1行ずつ見る。続けるなら true を返す
    pub(crate) fn each(&self, sql: &str, args: impl Params, mut row: impl FnMut(&Row<'_>) -> Result<bool>) -> Result<()> {
        let mut stmt = self.0.raw.prepare_cached(sql)?;
        let mut rows = stmt.query(args)?;
        while let Some(r) = rows.next()? {
            if !row(r)? {
                break;
            }
        }
        Ok(())
    }
    pub(crate) fn run(&self, sql: &str, args: impl Params) -> Result<usize> {
        Ok(self.0.raw.prepare_cached(sql)?.execute(args)?)
    }

    // ---- meta ----

    pub(crate) fn meta(&self, k: &str) -> Result<Option<String>> {
        self.get("SELECT v FROM meta WHERE k = ?", [k], |r| r.get(0))
    }
    pub(crate) fn set_meta(&self, k: &str, v: &str) -> Result<()> {
        self.run("INSERT OR REPLACE INTO meta VALUES (?, ?)", [k, v]).map(drop)
    }
    pub(crate) fn text(&self, k: &str) -> Result<Option<String>> {
        Ok(self.meta(k)?.and_then(|v| Some(Raw::parse(&v)?.string()?.into_owned())))
    }
    pub(crate) fn set_text(&self, k: &str, v: &str) -> Result<()> {
        let mut json = String::with_capacity(v.len() + 2);
        push_string(&mut json, v);
        self.set_meta(k, &json)
    }
    pub(crate) fn number(&self, k: &str) -> Result<i64> {
        Ok(self.meta(k)?.and_then(|v| v.parse().ok()).unwrap_or(0))
    }
    pub(crate) fn set_number(&self, k: &str, v: i64) -> Result<()> {
        self.set_meta(k, &v.to_string())
    }
    pub(crate) fn flag(&self, k: &str) -> Result<bool> {
        Ok(self.meta(k)?.as_deref() == Some("true"))
    }
    pub(crate) fn set_flag(&self, k: &str, v: bool) -> Result<()> {
        self.set_meta(k, if v { "true" } else { "false" })
    }
    /// いま保存されている登録。別の [`crate::Cloud`] が変えることがあるので、覚えている分ではなく、いつもこちらを正とする
    pub(crate) fn account(&self) -> Result<Option<Account>> {
        // 読めない登録を「ない」とすると、手元のものを別の人のものとして扱ってしまう
        self.meta("me")?.map(|v| Account::parse(&v).ok_or_else(|| Code::Local.into())).transpose()
    }
    pub(crate) fn set_account(&self, me: &Account) -> Result<()> {
        self.set_meta("me", &me.json())
    }
    pub(crate) fn wipe(&self) -> Result<()> {
        TABLES.iter().try_for_each(|t| self.run(&format!("DELETE FROM {t}"), []).map(drop))
    }
}

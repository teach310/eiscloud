//! 手元の記録。途中で落ちても、トランザクションの前か後のどちらかになる

use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, OptionalExtension, Params, Row, TransactionBehavior};

use crate::bodies::Bodies;
use crate::error::{Code, Result};
use crate::folder::Staging;
use crate::json::{Raw, push_string};
use crate::wire::Account;

/// 記録の形の番号。形を変えたら上げて、前の形から移す
pub const VERSION: i64 = 2;
const SCHEMA: &str = include_str!("schema.sql");
/// 2 で足した表
const SAVING: &str = include_str!("saving.sql");
/// 全部消したあと、ディスクにまだ残っているもの。ないときは、行もない
const ERASING: &str = "erasing";
/// 全部消すたびに、でたらめな値に替える。渡している途中の呼び出しが、全部消されたのかを見分ける
pub(crate) const WIPED: &str = "wiped";
/// save_file の書きかけ
pub(crate) struct Unsaved {
    pub temp: String,
    pub path: Vec<u8>,
}
/// 全部消すときのために、先に取っておく大きさ。消すにも、少し書く場所が要る（1GB の記録で 1MB ほど）
const SPARE: usize = 1 << 20;
/// ほかの接続を待つ時間
const WAIT: Duration = Duration::from_secs(5);

/// 全部消した結果。どちらでも、もう画面にも送信にも出ない
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Forgot {
    /// 中身も鍵も、記録のファイルに残っていない
    All,
    /// 別の接続が読んでいるか、置き場が足りず、消した中身と鍵が、記録のファイルにまだ残っている。
    /// 次に書くか、同期するか、開くときに、もう一度消す。いま消すなら、もう一度 [`crate::Cloud::forget`] を呼ぶ
    Partly,
}

/// 手元の記録。同じ記録を、2つの [`crate::Cloud`] で使ってもよい
pub struct Store {
    pub raw: Connection,
    spare: Option<PathBuf>,
    /// 消したものが、まだ残っている
    erasing: Cell<bool>,
    pub(crate) bodies: Bodies,
    pub(crate) staging: Staging,
    /// 元の場所に戻せなかった、渡されたファイル。全部消すときのほかは、消さない
    pub(crate) left: PathBuf,
    /// 同じものを2人で動かさないためのロックのファイル
    pub(crate) locks: PathBuf,
}

impl Store {
    /// フォルダの中の記録を開く。なければ作る。ほかの利用者には読めない形にする
    pub fn open(dir: &Path) -> Result<Store> {
        let path = dir.join("cloud.db");
        private_db(dir, &path).map_err(|_| Code::Local)?;
        Store::with(Connection::open(path)?, Some(dir.join("cloud.spare")), dir.join("bodies"), |name| dir.join(name))
    }
    /// 記録を端末に残さない。ファイルの中身だけは、bodies に置く
    pub fn in_memory(bodies: PathBuf) -> Result<Store> {
        let beside = bodies.clone();
        Store::with(Connection::open_in_memory()?, None, bodies, |name| beside.with_extension(name))
    }
    /// 記録を読むためにためた控え（SQLite のページと、準備した SQL 文）を捨てる。中身は変わらないので、できなくても何もしない
    pub(crate) fn release_memory(&self) {
        self.raw.flush_prepared_statement_cache();
        let _ = self.raw.execute_batch("PRAGMA shrink_memory");
    }
    fn with(raw: Connection, spare: Option<PathBuf>, bodies: PathBuf, beside: impl Fn(&str) -> PathBuf) -> Result<Store> {
        raw.set_prepared_statement_cache_capacity(96);
        raw.execute_batch("PRAGMA cache_size = -2048; PRAGMA foreign_keys = ON;")?;
        raw.busy_timeout(WAIT)?;
        // 新しい版のアプリが作った記録なら、何も書かずに断る。WAL に変えるのも、確認したあと
        let version = |raw: &Connection| raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
        if version(&raw)? > VERSION {
            return Err(Code::NewerStore.into());
        }
        to_wal(&raw)?;
        // FULL と fullfsync: 「書けた」と返す前に、ディスクへ書き切る。Mac では、頼まないとディスクの中のメモリに残る
        raw.execute_batch(
            "PRAGMA synchronous = FULL; PRAGMA fullfsync = ON; PRAGMA checkpoint_fullfsync = ON;
             PRAGMA secure_delete = ON; PRAGMA journal_size_limit = 4194304;",
        )?;
        let store = Store {
            raw,
            spare,
            erasing: Cell::new(false),
            bodies: Bodies::new(bodies),
            staging: Staging::new(beside("staging")),
            left: beside("left"),
            locks: beside("locks"),
        };
        store.tx(|tx| match version(&tx.0.raw)? {
            0 => Ok(tx.0.raw.execute_batch(&format!("{SCHEMA} {SAVING} PRAGMA user_version = {VERSION};"))?),
            1 => Ok(tx.0.raw.execute_batch(&format!("{SAVING} PRAGMA user_version = {VERSION};"))?),
            VERSION => Ok(()),
            _ => Err(Code::NewerStore.into()),
        })?;
        store.erasing.set(store.read(|tx| tx.meta(ERASING))?.is_some());
        store.erase_rest();
        store.keep_spare();
        Ok(store)
    }

    /// 全部消す。中身を塗りつぶすと、記録と同じだけの空きが要るので、行を外してから、ファイルを小さく作り直す
    /// mark は、全部消したことを、ほかの呼び出しが見分ける印（[`WIPED`]）。返すのは、結果と、消す前にあった書きかけ
    pub(crate) fn erase(&self, mark: &str) -> Result<(Forgot, Vec<Unsaved>)> {
        let mut saving = Vec::new();
        let all = self.unhurried(|| {
            saving = self.with_spare(|| self.wipe(mark))?;
            self.erasing.set(true);
            Ok(self.with_spare(|| self.clean()).unwrap_or(false))
        });
        // だめだったときも、次のために取り直す
        self.keep_spare();
        Ok((if all? { Forgot::All } else { Forgot::Partly }, saving))
    }
    /// 追記用のファイルから記録のファイルへの書き戻しを、work の間は、SQLite に任せない。
    /// 途中で書き戻すと、空けた場所を先に使い切り、最後まで消せなくなる
    fn unhurried<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let usual: i64 = self.raw.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))?;
        let set = |pages: i64| self.raw.query_row(&format!("PRAGMA wal_autocheckpoint = {pages}"), [], |_| Ok(()));
        set(0)?;
        let done = work();
        set(usual)?;
        done
    }
    /// 前に消し切れなかったものがあれば、もう一度試す。読んでいる相手は待たない
    pub(crate) fn erase_rest(&self) {
        if self.erasing.get() && self.raw.busy_timeout(Duration::ZERO).is_ok() {
            let _ = self.unhurried(|| self.clean());
            let _ = self.raw.busy_timeout(WAIT);
        }
    }
    fn wipe(&self, mark: &str) -> Result<Vec<Unsaved>> {
        // 表を順に空にするので、つながる行を1つずつ消すのも、塗りつぶすのも、要らない
        self.raw.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA secure_delete = OFF")?;
        let done = self.tx(|tx| {
            let saving = tx.all("SELECT temp, path FROM saving", [], |r| Ok(Unsaved { temp: r.get(0)?, path: r.get(1)? }))?;
            for table in tx.all("SELECT name FROM sqlite_schema WHERE type = 'table'", [], |r| r.get::<_, String>(0))? {
                tx.run(&format!("DELETE FROM {table}"), [])?;
            }
            tx.set_text(ERASING, "pages")?;
            tx.set_text(WIPED, mark)?;
            Ok(saving)
        });
        self.raw.execute_batch("PRAGMA foreign_keys = ON; PRAGMA secure_delete = ON")?;
        done
    }
    /// 消したものの前の姿を、記録のファイルと、追記用のファイル（-wal）から捨てる。別の接続が読んでいて、できなければ false
    fn clean(&self) -> Result<bool> {
        let left = self.raw.query_row("SELECT v FROM meta WHERE k = ?", [ERASING], |r| r.get::<_, String>(0)).optional()?;
        if left.as_deref() == Some("\"pages\"") {
            self.raw.execute_batch("VACUUM")?;
            self.raw.execute("UPDATE meta SET v = '\"log\"' WHERE k = ?", [ERASING])?;
        }
        if left.is_some() {
            if self.raw.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, bool>(0))? {
                return Ok(false);
            }
            self.raw.execute("DELETE FROM meta WHERE k = ?", [ERASING])?;
        }
        self.erasing.set(false);
        Ok(true)
    }
    /// できなければ、取っておいた場所を空けて、もう一度。ほかの接続を待つのは、1度だけにする
    fn with_spare<T>(&self, work: impl Fn() -> Result<T>) -> Result<T> {
        work().or_else(|e| match &self.spare {
            Some(path) if std::fs::remove_file(path).is_ok() => {
                self.raw.busy_timeout(Duration::ZERO)?;
                let done = work();
                self.raw.busy_timeout(WAIT)?;
                done
            }
            _ => Err(e),
        })
    }
    /// 取れなくても、使うのに差し支えはない。次に開いたときに、また試す
    fn keep_spare(&self) {
        let Some(path) = &self.spare else { return };
        let Ok(mut file) = create(path) else { return };
        if std::io::copy(&mut std::io::repeat(0).take(SPARE as u64), &mut file).is_err() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// 途中で失敗したら全部なかったことになる、ひとまとまりの読み書き。work の中では待てない
    pub fn tx<T>(&self, work: impl FnOnce(&Tx<'_>) -> Result<T>) -> Result<T> {
        let out = self.run(TransactionBehavior::Immediate, work)?;
        self.erase_rest();
        Ok(out)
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

/// フォルダの中の名前を、ディスクへ書き切る
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}
/// フォルダを、ファイルのようには開けない
#[cfg(not(unix))]
pub(crate) fn sync_dir(_: &Path) -> std::io::Result<()> {
    Ok(())
}
/// path そのものの名前を、ディスクへ書き切る。書き切ったら true。
/// 親のフォルダは、使う側のものとは限らない。通れて書けるだけで読めないと、書き切れないが、使うのには困らないので、失敗にせず false
pub(crate) fn sync_parent(path: &Path) -> std::io::Result<bool> {
    let synced = match path.parent() {
        Some(dir) if dir.as_os_str().is_empty() => sync_dir(Path::new(".")),
        Some(dir) => sync_dir(dir),
        None => Ok(()),
    };
    match synced {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(false),
        synced => synced.map(|()| true),
    }
}
/// 本人だけのフォルダにする。なければ作る
#[cfg(unix)]
pub(crate) fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::fs::{DirBuilder, set_permissions};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    set_permissions(dir, PermissionsExt::from_mode(0o700))
}
/// 権限の仕組みが違う OS では、置き場所のフォルダの決まりに任せる。使う側が、本人だけのフォルダを渡す
#[cfg(not(unix))]
pub(crate) fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}
/// 前からあるファイルを、開かずに、本人だけのものに直す
pub(crate) fn private_file(_path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::set_permissions(_path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(())
}
/// 本人だけのフォルダの中の、本人だけのファイルを、読み書きできるように開く。なければ作る。前からあるものも、本人だけのものに直す
pub(crate) fn private(dir: &Path, name: &str) -> std::io::Result<File> {
    private_dir(dir)?;
    let path = dir.join(name);
    let mut how = private_options();
    let file = how.read(true).create(true).truncate(false).open(&path)?;
    private_file(&path)?;
    Ok(file)
}
/// 登録の鍵を置く記録のファイルを、本人だけのものにして用意する。-wal と -shm は、SQLite が同じ権限で作る。
/// 前からあるファイルは、開かない。SQLite のロックは、同じプロセスがそのファイルをどこかで閉じると、全部外れる
fn private_db(dir: &Path, path: &Path) -> std::io::Result<()> {
    private_dir(dir)?;
    match create(path) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => private_file(path),
        Err(e) => Err(e),
        // 電源が切れても、フォルダごとなくならないように。親を書き切れない置き場所では、OS が書き切るのに任せる
        Ok(_) => sync_dir(dir).and_then(|()| sync_parent(dir)).map(drop),
    }
}
/// ないときだけ、本人だけのファイルを作る
pub(crate) fn create(path: &Path) -> std::io::Result<File> {
    private_options().read(true).create_new(true).open(path)
}
/// 作るときは、はじめから本人だけのものにする
fn private_options() -> OpenOptions {
    let mut how = OpenOptions::new();
    how.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    how
}
/// 追記して書く形にする。はじめて開くのが、ほかのプロセスと同時だと、SQLite は待たずに断るので、ここで待つ
fn to_wal(raw: &Connection) -> Result<()> {
    let until = Instant::now() + WAIT;
    loop {
        match raw.execute_batch("PRAGMA journal_mode = WAL") {
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            done => return Ok(done?),
        }
    }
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
}

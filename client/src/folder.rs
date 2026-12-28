//! 大きなファイルを、写しを増やさずにやりとりする。渡すときは置き場へ付け替え、受け取るときは指定した場所に直接書く

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::params;

use crate::bodies::{Body, CHUNK, FileHash, Writing};
use crate::cloud::Cloud;
use crate::enqueue::view;
use crate::error::{Code, Error, Result};
use crate::files::{Progress, Sink};
use crate::outside::{away, new_id};
use crate::store::{Tx, private, private_file};
use crate::wire::FileRef;

/// ファイルのハッシュは、4MB ごとの SHA-256（16進）をつなげた文字の SHA-256（[`FileHash`]）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added {
    pub id: String,
    pub size: u64,
    pub hash: String,
}

const KEY: &str = "key";
/// 渡す前の写しを作る所。開くたびに、自分だけのフォルダを作る。
/// 中の鍵のファイルを、開いている間ずっとロックするので、強制終了しても、残ったものだと分かる
pub(crate) struct Staging {
    root: PathBuf,
    mine: Arc<Mutex<Option<Mine>>>,
}
struct Mine {
    dir: PathBuf,
    /// 閉じると、ロックが外れる
    _key: File,
}
impl Staging {
    pub fn new(root: PathBuf) -> Staging {
        Staging { root, mine: Arc::default() }
    }
    /// 作る人と片づける人の順番を決めるファイル。フォルダを作ってから鍵をロックするまでの間に、片づけられないように
    fn turn(root: &Path) -> io::Result<File> {
        private(root, "lock")
    }
    /// 自分だけのフォルダ。はじめて呼んだときに作る
    fn open(&self, name: String) -> impl FnOnce() -> io::Result<PathBuf> + Send + 'static {
        let (root, mine) = (self.root.clone(), self.mine.clone());
        move || {
            let mut mine = mine.lock().map_err(|_| ErrorKind::Other)?;
            if let Some(mine) = &*mine {
                return Ok(mine.dir.clone());
            }
            let turn = Staging::turn(&root)?;
            turn.lock()?;
            let dir = root.join(name);
            let key = private(&dir, KEY)?;
            key.try_lock().map_err(io::Error::from)?;
            *mine = Some(Mine { dir: dir.clone(), _key: key });
            Ok(dir)
        }
    }
    /// もう開いていない人のフォルダを消す
    pub fn sweep(&self) -> impl FnOnce() -> io::Result<()> + Send + 'static {
        let (root, mine) = (self.root.clone(), self.mine.clone());
        move || {
            if !root.try_exists()? {
                return Ok(());
            }
            let turn = Staging::turn(&root)?;
            match turn.try_lock() {
                Err(TryLockError::WouldBlock) => return Ok(()), // ほかの人が作っているか、片づけている
                other => other.map_err(io::Error::from)?,
            }
            let mine = mine.lock().map_err(|_| ErrorKind::Other)?;
            for entry in std::fs::read_dir(&root)? {
                let entry = entry?;
                let dir = entry.path();
                // 自分の鍵は、ほかで開いて閉じない。それだけでロックが外れる OS がある
                if !entry.file_type()?.is_dir() || mine.as_ref().is_some_and(|m| m.dir == dir) {
                    continue;
                }
                match File::open(dir.join(KEY)).map(|key| key.try_lock()) {
                    Ok(Err(_)) => continue,
                    Err(e) if e.kind() != ErrorKind::NotFound => continue,
                    // ロックが取れたか、鍵を作る前に終わっている。順番を持っているので、いま作っている人はいない
                    Ok(Ok(())) | Err(_) => std::fs::remove_dir_all(&dir)?,
                }
            }
            Ok(())
        }
    }
    /// 自分のフォルダの中身を消す
    pub fn clear(&self) -> impl FnOnce() -> io::Result<()> + Send + 'static {
        let mine = self.mine.clone();
        move || {
            let mine = mine.lock().map_err(|_| ErrorKind::Other)?;
            let Some(mine) = &*mine else { return Ok(()) };
            for entry in std::fs::read_dir(&mine.dir)? {
                let entry = entry?;
                if entry.file_name() == KEY {
                    continue;
                }
                if entry.file_type()?.is_dir() { std::fs::remove_dir_all(entry.path())? } else { std::fs::remove_file(entry.path())? }
            }
            Ok(())
        }
    }
}

/// path にある、ふつうのファイルを、読み書きできるように開く。リンクや別の種類のもの、ほかの名前でも指されているもの（ハードリンク）は、
/// 中身がほかの場所と同じかもしれないので断る
fn plain(path: &Path) -> Result<File> {
    let ordinary = |m: &std::fs::Metadata| {
        #[cfg(unix)]
        let alone = std::os::unix::fs::MetadataExt::nlink(m) == 1;
        #[cfg(not(unix))]
        let alone = true;
        m.is_file() && alone
    };
    if !ordinary(&std::fs::symlink_metadata(path)?) {
        return Err(Code::Invalid.into());
    }
    private_file(path)?;
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    // 見てから開くまでの間に、替えられていないか
    let (now, opened) = (std::fs::symlink_metadata(path)?, file.metadata()?);
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        (now.dev(), now.ino()) == (opened.dev(), opened.ino())
    };
    #[cfg(not(unix))]
    let same = true;
    if ordinary(&now) && ordinary(&opened) && same { Ok(file) } else { Err(Code::Invalid.into()) }
}
/// 受け取る先。なければ作る。ほかで受け取っている最中か、やめた受け取りがまだ書いていれば `Local`
fn target(path: &Path) -> Result<File> {
    let file = match crate::store::create(path) {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => plain(path)?,
        made => made?,
    };
    match file.try_lock() {
        Err(TryLockError::WouldBlock) => Err(Code::Local.into()),
        // ロックを使えない所でも、受け取れるようにする
        _ => Ok(file),
    }
}
/// 全部を読んで、ディスクへ書き切る。大きさとハッシュを返す
fn measure(path: &Path, part: u64) -> Result<FileHash> {
    let mut file = plain(path)?;
    let mut hash = FileHash::with_part(part);
    hash.read(&mut file)?;
    file.sync_all()?;
    Ok(hash)
}

/// 失われていて、この端末が送り直してもいないファイル。件が使っていなければ `NoFile`
fn wanted(tx: &Tx<'_>, person: &str, group: &str, id: &str) -> Result<Option<FileRef>> {
    if view(tx, person, group)?.is_none() {
        return Err(Code::NotFound.into());
    }
    let sql = "SELECT size, hash, missing FROM refs WHERE group_id = ? AND id = ? ORDER BY item LIMIT 1";
    let r = tx.get(sql, [group, id], |r| Ok(FileRef { id: id.into(), size: r.get(0)?, hash: r.get(1)?, missing: r.get(2)? }))?;
    let r = r.ok_or(Code::NoFile)?;
    let there = "SELECT 1 FROM files WHERE group_id = ? AND id = ? AND state <> 'getting'";
    Ok(if r.missing && tx.get(there, [group, id], |_| Ok(()))?.is_none() { Some(r) } else { None })
}
/// 置き場へ付け替える直前の確認
type Still<'a> = &'a dyn Fn(&Tx<'_>) -> Result<bool>;

impl Cloud {
    /// [`Cloud::add_placed`] に渡すものを作るためのフォルダ。置き場と同じディスクにある。
    /// 開いた人ごとに別で、終わったあとに残ったものは、次にだれかが開いたときに消える。中の `key` には、さわらないこと
    pub async fn staging(&self) -> Result<PathBuf> {
        Ok(away(&*self.outside, self.store.staging.open(new_id(&*self.outside))).await??)
    }

    /// もう置いてあるファイルを、[`Cloud::add_file`] のように足す。写しを作らず、置き場へ付け替えるので、
    /// うまくいけば path にはなくなり、だめなら path に残る。path は、置き場と同じディスクの、ふつうのファイル（[`Cloud::staging`] の中に作る）。
    ///
    /// 渡したあとは、そのファイルをどこからも書き換えないこと。開いたままのものが書き換えると、サーバーがハッシュの違いに気づいて断る。
    /// 大きさが同じなら、[`crate::FileView`] の error が `Changed` になって止まり、使う件も送られない。[`Cloud::stop_file`] で取りやめて、足し直す。
    /// 大きさが変わっていれば、使う件が「送れなかった分」に入る
    pub async fn add_placed(&self, group: &str, path: &Path) -> Result<Added> {
        let me = self.me_now()?;
        if self.store.read(|tx| view(tx, &me.person, group))?.is_none() {
            return Err(Code::NotFound.into());
        }
        let hash = self.measured(path).await?;
        let id = new_id(&*self.outside);
        self.place(&me.key, group, &id, path, &hash, None).await?;
        self.changed();
        Ok(Added { id, size: hash.size(), hash: hash.root() })
    }
    /// サーバーが中身を失ったファイル（[`crate::ItemFile`] の missing）を、同じ ID のまま送り直す。path の扱いは [`Cloud::add_placed`] と同じ。
    /// もう失われていないか、送り直すところなら、path を残して false。中身が違えば `Changed`、件が使っていなければ `NoFile`
    pub async fn give_file(&self, group: &str, id: &str, path: &Path) -> Result<bool> {
        let me = self.me_now()?;
        let Some(want) = self.store.read(|tx| wanted(tx, &me.person, group, id))? else { return Ok(false) };
        let hash = self.measured(path).await?;
        if hash.size() != want.size.unsigned_abs() || hash.root() != want.hash {
            return Err(Code::Changed.into());
        }
        // 読んでいる間に、ほかの端末か、別の Cloud が送り直したかもしれない
        let still = |tx: &Tx<'_>| Ok(wanted(tx, &me.person, group, id)?.as_ref() == Some(&want));
        let placed = self.place(&me.key, group, id, path, &hash, Some(&still)).await?;
        self.changed();
        Ok(placed)
    }
    async fn measured(&self, path: &Path) -> Result<FileHash> {
        let (path, part) = (path.to_owned(), self.options.part_bytes);
        away(&*self.outside, move || measure(&path, part)).await?
    }
    /// 置き場へ付け替えて、まだ送っていないものとして記録する。
    /// still があれば、失われた中身の送り直しで、もう要らなければ、付け替えずに false
    async fn place(&self, key: &str, group: &str, id: &str, path: &Path, hash: &FileHash, still: Option<Still<'_>>) -> Result<bool> {
        let new = still.is_none();
        let body = new_id(&*self.outside);
        let (size, root) = (i64::try_from(hash.size()).map_err(|_| Code::TooLarge)?, hash.root());
        // 先に記録する。別の Cloud が、だれのものでもない中身として片づけないように
        let wanted = self.write_as(key, |tx| {
            if let Some(still) = still
                && !still(tx)?
            {
                return Ok(false);
            }
            tx.run(
                "INSERT OR REPLACE INTO files VALUES (?, ?, ?, ?, 'adding', ?, ?, ?, 0, 0, 0, 0, NULL, 0, 0, NULL)",
                params![group, id, size, root, body, new, self.outside.now()],
            )?;
            Ok(true)
        })?;
        if !wanted {
            return Ok(false);
        }
        let (bodies, from, name) = (self.store.bodies.clone(), path.to_owned(), body.clone());
        let moved = away(&*self.outside, move || bodies.take(&from, &name)).await.and_then(|done| Ok(done?));
        let done = moved.and_then(|()| {
            self.write_as(key, |tx| {
                for (n, part) in hash.parts().iter().enumerate() {
                    tx.run("INSERT INTO hashes VALUES (?, ?, ?)", params![body, n as i64, part])?;
                }
                let sql = "UPDATE files SET state = 'unsent', resend = ? WHERE group_id = ? AND id = ? AND body = ?";
                // 待つ間に、端末から全部消したかもしれない
                if tx.run(sql, params![!new, group, id, body])? == 0 { Err(Code::Unregistered.into()) } else { Ok(()) }
            })
        });
        if let Err(e) = done {
            // 付け替えていたら、元に戻す。全部消したあとなら、戻さずに消す
            if e.0 != Code::Unregistered {
                let (bodies, to, name) = (self.store.bodies.clone(), path.to_owned(), body.clone());
                away(&*self.outside, move || bodies.put_back(&name, &to)).await?;
            }
            self.store.tx(|tx| tx.run("DELETE FROM files WHERE group_id = ? AND id = ? AND body = ?", [group, id, &body]))?;
            self.collect().await?;
            return Err(e);
        }
        Ok(true)
    }

    /// 中身を、置き場に残さず、to に直接書く。全部のハッシュを確かめ、ディスクへ書き切ってから返す。それまで、to を使わないこと。
    /// to のフォルダを書き切るのは、使う側でする。from は [`Cloud::open_file`] と同じ。
    ///
    /// 途中で終わったら、同じ to で、もう一度呼ぶと続きから受け取る。to は、ファイルの ID とハッシュごとに分ける。同時に2回渡すと、あとのほうは `Local`。
    /// to に、リンクや別の種類のもの、ほかの名前でも指されているファイルがあれば、さわらずに `Invalid`。
    /// まとまりが見えなくなったら `NotFound`、届いたもののハッシュが違えば `Server` で、どちらも to を消す
    pub async fn save_file(&self, group: &str, id: &str, from: Option<&FileRef>, to: &Path, progress: Option<Progress>) -> Result<Added> {
        let me = self.me_now()?;
        let (r, had) = self.find(&me, group, id, from).await?;
        let size = u64::try_from(r.size).map_err(|_| Code::Server)?;
        let tell = |done| {
            if let Some(progress) = &progress {
                progress(done, size);
            }
        };
        let (path, part) = (to.to_owned(), self.options.part_bytes);
        let sink = away(&*self.outside, move || resume(&target(&path)?, size, part)).await??;
        let got = match had {
            Some(body) => away(&*self.outside, move || copy(sink, body, part)).await?,
            None if r.missing => Err(Code::NoFile.into()),
            None => {
                let _slot = self.files.slots.acquire().await.map_err(|_| Code::Local)?;
                self.pull(&me, group, &r, sink, &tell).await
            }
        };
        // 待つ間に、まとまりが見えなくなっていたら、途中まででも渡さない
        let own = from.is_none() && r.hash.is_empty();
        let got = if !own && self.store.read(|tx| view(tx, &me.person, group))?.is_none() { Err(Code::NotFound.into()) } else { got };
        let done = match got {
            Ok(sink) => {
                let hash = sink.root();
                if sink.to.len == size && (r.hash.is_empty() || hash == r.hash) {
                    away(&*self.outside, move || sink.to.flush(false)).await??;
                    tell(size);
                    return Ok(Added { id: id.into(), size, hash });
                }
                Error(Code::Server)
            }
            Err(e) => e,
        };
        if matches!(done.0, Code::Server | Code::NotFound) {
            let path = to.to_owned();
            away(&*self.outside, move || std::fs::remove_file(path)).await??;
        }
        Err(done)
    }
}

/// 前に受け取ったところまでを読み直す。部分の途中で終わっている分は、書き切れていないかもしれないので捨てる
fn resume(file: &File, size: u64, part: u64) -> Result<Sink> {
    let mut to = Writing::outside(file.try_clone()?)?;
    if to.len > size {
        to.cut(0)?;
    }
    let mut hash = FileHash::with_part(part);
    hash.read(&mut to.body())?;
    let mut parts = hash.parts();
    if to.len < size {
        let whole = to.len / part;
        parts.truncate(usize::try_from(whole).map_err(|_| Code::Local)?);
        to.cut(whole * part)?;
    }
    Ok(Sink::new(String::new(), to, size, parts))
}
/// 端末にある中身を写す
fn copy(mut sink: Sink, mut from: Body, part: u64) -> Result<Sink> {
    sink.to.cut(0)?;
    sink = Sink::new(String::new(), sink.to, from.size(), Vec::new());
    loop {
        let mut buf = Vec::new();
        Read::by_ref(&mut from).take((CHUNK as u64).min(part - sink.to.len % part)).read_to_end(&mut buf)?;
        if buf.is_empty() {
            return Ok(sink);
        }
        let full;
        (sink, full) = sink.push(buf, part, None)?;
        if full.is_some() {
            return Err(Code::DeviceFull.into());
        }
    }
}

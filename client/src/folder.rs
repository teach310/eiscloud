//! 大きなファイルを、写しを増やさずにやりとりする。渡すときは置き場へ付け替え、受け取るときは指定した場所のフォルダに直接書く

use std::fs::{File, Metadata, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::params;
use sha2::{Digest, Sha256};

use crate::bodies::{Body, CHUNK, FileHash, Writing};
use crate::cloud::Cloud;
use crate::enqueue::view;
use crate::error::{Code, Error, PlaceError, Result};
use crate::files::{Progress, Sink};
use crate::outside::{away, hex, new_id};
use crate::store::{Tx, Unsaved, WIPED, private, private_dir, private_file, sync_dir, sync_parent};
use crate::wire::{Account, FileRef};

/// ファイルのハッシュは、4MB ごとの SHA-256（16進）をつなげた文字の SHA-256（[`FileHash`]）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added {
    pub id: String,
    pub size: u64,
    pub hash: String,
}

const KEY: &str = "key";
/// 受け取る途中の名前のはじめ。あとに、でたらめな 32 桁が続く
const TEMP: &str = ".eiscloud-";
/// 使われなくなった書きかけを捨てるまで
const UNSAVED_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// 開いた人のフォルダの名前
fn ours(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|n| n.len() == 32 && n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}
/// 本人が、置き場の中をリンクに替えていたら、リンク先にはさわらない
fn linked(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        there => Ok(there?.file_type().is_symlink()),
    }
}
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
            if linked(&root)? {
                return Err(ErrorKind::InvalidInput.into());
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
            if linked(&root)? || !root.try_exists()? {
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
                if !entry.file_type()?.is_dir() || !ours(&entry.file_name()) || mine.as_ref().is_some_and(|m| m.dir == dir) {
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
/// 同じものを2人で動かさないためのロック。ファイルは、終わっても消さない（消すと、2人が別のファイルをロックすることがある）
enum Lock {
    Mine(Arc<File>),
    /// ほかで動いている
    Busy,
    /// ロックを使えない置き場。動いているかを見分けられない
    Unknown,
}
fn claim(dir: &Path, key: &[u8]) -> io::Result<Lock> {
    let file = private(dir, &hex(&Sha256::digest(key)))?;
    Ok(match file.try_lock() {
        Ok(()) => Lock::Mine(Arc::new(file)),
        Err(TryLockError::WouldBlock) => Lock::Busy,
        Err(TryLockError::Error(_)) => Lock::Unknown,
    })
}

/// 全部を読んで、ディスクへ書き切る。大きさとハッシュと、読んだファイルを返す
fn measure(path: &Path, part: u64) -> Result<(FileHash, File)> {
    let mut file = plain(path)?;
    let mut hash = FileHash::with_part(part);
    hash.read(&mut file)?;
    file.sync_all()?;
    Ok((hash, file))
}
/// 2つが同じファイルか
fn same(a: &Metadata, b: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (a.dev(), a.ino()) == (b.dev(), b.ino())
    }
    #[cfg(not(unix))]
    {
        a.len() == b.len() && a.modified().ok() == b.modified().ok()
    }
}
/// 置き場に付け替えた body を、to に戻す。上書きしないように、rename ではなく hard_link を使う。
/// 戻せなければ left の下に移す。返すのは、戻せなかったときの、いまある場所
fn restore(body: &Path, to: &Path, left: &Path, name: &str) -> Option<PathBuf> {
    // まだ付け替えていなかった
    if std::fs::symlink_metadata(body).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
        return None;
    }
    if std::fs::hard_link(body, to).is_ok() {
        // 戻した名前を書き切ってから、置き場の名前を消す。消せなくても、置き場の片づけで消える
        if sync_parent(to).is_ok() {
            let _ = std::fs::remove_file(body);
        }
        return None;
    }
    let kept = left.join(name);
    match private_dir(left).and_then(|()| std::fs::rename(body, &kept)) {
        Ok(()) => {
            let _ = sync_dir(left).and_then(|()| sync_parent(left));
            Some(kept)
        }
        Err(_) => Some(body.to_owned()),
    }
}

/// 失われていて、この端末が送り直してもいないファイル。件が使っていなければ `NoFile`
fn wanted(tx: &Tx<'_>, person: &str, group: &str, id: &str) -> Result<Option<FileRef>> {
    if view(tx, person, group)?.is_none() {
        return Err(Code::NotFound.into());
    }
    let sql = "SELECT size, hash, missing FROM refs WHERE group_id = ? AND id = ? ORDER BY item LIMIT 1";
    let r = tx.get(sql, [group, id], |r| Ok(FileRef { id: id.into(), size: r.get(0)?, hash: r.get(1)?, missing: r.get(2)? }))?;
    let r = r.ok_or(Code::NoFile)?;
    // 足している途中のものは、途中で終わったのかもしれないので、数えない
    let there = "SELECT 1 FROM files WHERE group_id = ? AND id = ? AND state NOT IN ('getting', 'adding')";
    Ok(if r.missing && tx.get(there, [group, id], |_| Ok(()))?.is_none() { Some(r) } else { None })
}
/// 置き場へ付け替える直前の確認
type Still<'a> = &'a dyn Fn(&Tx<'_>) -> Result<bool>;

impl Cloud {
    /// [`Cloud::add_placed`] に渡すものを作るためのフォルダ。置き場と同じディスクにある。
    /// 開いた人ごとに別で、終わったあとに残ったものは、次にだれかが開いたときと [`Cloud::forget`] で消える。中の `key` には、さわらないこと
    pub async fn staging(&self) -> Result<PathBuf> {
        Ok(away(&*self.outside, self.store.staging.open(new_id(&*self.outside))).await??)
    }

    /// もう置いてあるファイルを、[`Cloud::add_file`] のように足す。写しを作らず、置き場へ付け替えるので、
    /// うまくいけば path にはなくなり、だめなら path に戻る。path は、置き場と同じディスクの、ふつうのファイル（[`Cloud::staging`] の中に作る）。
    ///
    /// **渡すのは、写しだけにする。件を書き終えるまで、元のファイルを消さないこと。** 途中で強制終了すると、path には戻せない。
    /// 戻す先に新しいファイルができていた、などで戻せないときは、上書きせず、[`PlaceError::left`] の場所に残す。
    /// [`Cloud::forget`] は、渡している途中のファイルも消す。
    ///
    /// 渡し終えるまでも、渡したあとも、そのファイルを替えたり、書き換えたりしないこと。開いたままのものが書き換えると、サーバーがハッシュの違いに気づいて断る。
    /// 大きさが同じなら、[`crate::FileView`] の error が `Changed` になって止まり、使う件も送られない。[`Cloud::stop_file`] で取りやめて、足し直す。
    /// 大きさが変わっていれば、使う件が「送れなかった分」に入る。
    /// このあとの [`crate::Writer::put_if`] が `Changed` なら、ファイルはもう置き場にある。どの件からも使われないまま 7 日たつと消える
    pub async fn add_placed(&self, group: &str, path: &Path) -> std::result::Result<Added, PlaceError> {
        let me = self.me_now()?;
        if self.store.read(|tx| view(tx, &me.person, group))?.is_none() {
            return Err(Code::NotFound.into());
        }
        let (hash, file) = self.measured(path).await?;
        let id = new_id(&*self.outside);
        self.place(&me, Placing { group, id: &id, path, hash: &hash, file, still: None, lock: None }).await?;
        self.changed();
        Ok(Added { id, size: hash.size(), hash: hash.root() })
    }
    /// サーバーが中身を失ったファイル（[`crate::ItemFile`] の missing）を、同じ ID のまま送り直す。path の扱いは [`Cloud::add_placed`] と同じ。
    /// true は、送る順番に入れたということで、サーバーが預かるまで、中身はこの端末にしかない。まとまりが見えなくなっても残し、また見えたら送る。
    /// 見えなくなったと気づいてから 7 日たって開いたときには消す（送信待ちや「送れなかった分」が使う間は残す）。
    /// もう失われていないか、送り直すところなら、path を残して false。中身が違えば `Changed`、件が使っていなければ `NoFile`、
    /// 同じファイルを別の処理がいま渡していれば `Busy`。前に途中で終わっていれば、もう一度渡せる
    /// （ロックを使えない置き場では、途中で終わったかを見分けられないので `Local`。7日たって開き直すと渡せる）
    pub async fn give_file(&self, group: &str, id: &str, path: &Path) -> std::result::Result<bool, PlaceError> {
        let me = self.me_now()?;
        let Some(want) = self.store.read(|tx| wanted(tx, &me.person, group, id))? else { return Ok(false) };
        let (locks, key) = (self.store.locks.clone(), format!("{group}\n{id}"));
        let lock = match away(&*self.outside, move || claim(&locks, key.as_bytes())).await?.map_err(Error::from)? {
            Lock::Mine(lock) => Some(lock),
            Lock::Busy => return Err(Code::Busy.into()),
            Lock::Unknown => None,
        };
        let (hash, file) = self.measured(path).await?;
        if hash.size() != want.size.unsigned_abs() || hash.root() != want.hash {
            return Err(Code::Changed.into());
        }
        // 読んでいる間に、ほかの端末か、別の Cloud が送り直したかもしれない
        let still = |tx: &Tx<'_>| Ok(wanted(tx, &me.person, group, id)?.as_ref() == Some(&want));
        let placed = self.place(&me, Placing { group, id, path, hash: &hash, file, still: Some(&still), lock }).await?;
        self.changed();
        Ok(placed)
    }
    async fn measured(&self, path: &Path) -> Result<(FileHash, File)> {
        let (path, part, bodies) = (path.to_owned(), self.options.part_bytes, self.store.bodies.clone());
        away(&*self.outside, move || {
            // 置き場の中のものは断る。行を替えた片づけで、渡されたもの自体が消えることがある
            if bodies.holds(&path) { Err(Code::Invalid.into()) } else { measure(&path, part) }
        })
        .await?
    }
    /// 置き場へ付け替えて、まだ送っていないものとして記録する。
    /// still があれば、失われた中身の送り直しで、もう要らなければ、付け替えずに false
    async fn place(&self, me: &Account, p: Placing<'_>) -> std::result::Result<bool, PlaceError> {
        let Placing { group, id, path, hash, file, still, lock } = p;
        let new = still.is_none();
        let body = new_id(&*self.outside);
        let (size, root) = (i64::try_from(hash.size()).map_err(|_| Code::TooLarge)?, hash.root());
        // 先に記録する。別の Cloud が、だれのものでもない中身として片づけないように
        let before = self.write_as(&me.key, |tx| {
            if let Some(still) = still {
                if !still(tx)? {
                    return Ok(None);
                }
                // 途中の行が残っている。ロックを持てたなら、途中で終わったものなので、替えてやり直す
                let adding = "SELECT added FROM files WHERE group_id = ? AND id = ? AND state = 'adding'";
                if let Some(added) = tx.get(adding, [group, id], |r| r.get::<_, bool>(0))?
                    && (added || lock.is_none())
                {
                    return Err(Code::Local.into());
                }
            }
            tx.run(
                "INSERT OR REPLACE INTO files VALUES (?, ?, ?, ?, 'adding', ?, ?, ?, 0, 0, 0, 0, NULL, 0, 0, NULL, 0, NULL)",
                params![group, id, size, root, body, new, self.outside.now()],
            )?;
            Ok(Some(tx.meta(WIPED)?))
        })?;
        let Some(before) = before else { return Ok(false) };
        if !new {
            // 途中で終わったものの行を替えたら、その中身は、もうだれも指していない
            self.dropped().set(true);
            self.clean_up().await;
        }
        let (bodies, from, name, held) = (self.store.bodies.clone(), path.to_owned(), body.clone(), lock.clone());
        // ロックは、呼んだ側がやめても、付け替えが終わるまで持つ
        let moved = away(&*self.outside, move || -> Result<()> {
            let _lock = held;
            bodies.take(&from, &name)?;
            // 読んでから付け替えるまでの間に、別のファイルに替わっていたら、確認していないものは送らない
            let taken = std::fs::symlink_metadata(bodies.path(&name))?;
            if same(&file.metadata()?, &taken) { Ok(()) } else { Err(Code::Changed.into()) }
        })
        .await
        .and_then(|done| done);
        let done = moved.and_then(|()| {
            self.write_as(&me.key, |tx| {
                if view(tx, &me.person, group)?.is_none() {
                    return Err(Code::NotFound.into());
                }
                for (n, part) in hash.parts().iter().enumerate() {
                    tx.run("INSERT INTO hashes VALUES (?, ?, ?)", params![body, n as i64, part])?;
                }
                // 送り直しで渡されたものは、ここにしかないので、サーバーが預かるまで消さない
                let sql = "UPDATE files SET state = 'unsent', resend = ?1, given = ?1 WHERE group_id = ?2 AND id = ?3 AND body = ?4";
                if tx.run(sql, params![!new, group, id, body])? == 0 { Err(Code::Local.into()) } else { Ok(()) }
            })
        });
        let Err(e) = done else { return Ok(true) };
        // 中身を消してよいのは、待つ間に端末から全部消したときだけ。読めなければ、消さずに戻す
        let wiped = self.store.read(|tx| tx.meta(WIPED)).is_ok_and(|now| now != before);
        let from = self.store.bodies.path(&body);
        let left = if wiped {
            away(&*self.outside, move || std::fs::remove_file(from).err()).await?;
            None
        } else {
            let (to, left, name, held) = (path.to_owned(), self.store.left.clone(), body.clone(), lock);
            away(&*self.outside, move || {
                let _lock = held;
                restore(&from, &to, &left, &name)
            })
            .await?
        };
        // 行を消すのは、戻し終えたあと。先に消すと、別の Cloud の片づけが中身を消す
        if left.as_ref() == Some(&self.store.bodies.path(&body)) {
            // 動かせなかった。中身が片づけで消えないように、行を残す
            let sql = "UPDATE files SET at = ? WHERE group_id = ? AND id = ? AND body = ?";
            self.store.tx(|tx| tx.run(sql, params![i64::MAX, group, id, body]))?;
        } else {
            self.store.tx(|tx| tx.run("DELETE FROM files WHERE group_id = ? AND id = ? AND body = ?", [group, id, &body]))?;
            let _ = self.collect().await;
        }
        Err(PlaceError { code: e.0, left })
    }

    /// 中身を、置き場に残さず、to に受け取る。全部のハッシュを確かめ、ディスクへ書き切ってから、to の名前を付ける。
    /// to のフォルダを書き切るのは、使う側でする。from は [`Cloud::open_file`] と同じ。
    ///
    /// **to に何かあれば（空のファイルやリンクも）、通信せず、さわらずに `Invalid`。** 途中のものは、to と同じフォルダの、
    /// `.eiscloud-` で始まる名前に書き、終わってから、上書きしない方法（hard_link）で to に付け替える。フォルダを見張る側は、この名前を無視すること。
    /// 途中で終わったら、同じ to で、もう一度呼ぶと続きから受け取る（全部そろっていたものは、中身を確認してから名前を付ける）。同じ to に同時に2回頼むと、あとのほうは `Busy`。
    /// 終わる途中で落ちると、to に全部そろったファイルがあって `Invalid` になることがある。そのときは [`crate::file_hash`] で確認する。
    /// まとまりが見えなくなったら `NotFound`、届いたもののハッシュが違えば `Server` で、どちらも途中のものを消す。
    /// 使われなくなった途中のものは、7 日たって開いたときと、[`Cloud::forget`] で消える。hard_link を使えない置き場では `Local`
    pub async fn save_file(&self, group: &str, id: &str, from: Option<&FileRef>, to: &Path, progress: Option<Progress>) -> Result<Added> {
        let me = self.me_now()?;
        let to = std::path::absolute(to).map_err(|_| Code::Invalid)?;
        let (dir, path) = (to.parent().ok_or(Code::Invalid)?.to_owned(), bytes_of(&to)?);
        let at = to.clone();
        away(&*self.outside, move || match std::fs::symlink_metadata(at) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::from(e)),
            Ok(_) => Err(Code::Invalid.into()),
        })
        .await??;
        let (r, had) = self.find(&me, group, id, from).await?;
        let size = u64::try_from(r.size).map_err(|_| Code::Server)?;
        let tell = |done| {
            if let Some(progress) = &progress {
                progress(done, size);
            }
        };
        let (locks, key) = (self.store.locks.clone(), path.clone());
        let lock = match away(&*self.outside, move || claim(&locks, &key)).await?? {
            Lock::Mine(lock) => Some(lock),
            Lock::Busy => return Err(Code::Busy.into()),
            Lock::Unknown => None,
        };
        let wiped = self.store.read(|tx| tx.meta(WIPED))?;
        // 続きから使えるのは、記録にある名前で、同じファイルのものだけ。ほかは片づける
        let mut found = None;
        if lock.is_some() {
            let sql = "SELECT temp, group_id = ?2 AND id = ?3 AND size = ?4 AND hash = ?5 AND NOT (done AND hash = ''), done FROM saving WHERE path = ?1";
            let rows = self.store.read(|tx| {
                tx.all(sql, params![path, group, id, r.size, r.hash], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, bool>(2)?))
                })
            })?;
            for (name, mine, done) in rows {
                let temp = dir.join(&name);
                if mine && found.is_none() {
                    let (at, part, hash) = (temp.clone(), self.options.part_bytes, r.hash.clone());
                    if let Some(file) = away(&*self.outside, move || open_temp(&at, done, size, part, &hash)).await?? {
                        found = Some((name, file, done));
                        continue;
                    }
                }
                if away(&*self.outside, move || discard(&temp)).await? {
                    self.unsave(&name)?;
                }
            }
        }
        let (name, file, done) = match found {
            Some(found) => found,
            None => {
                let name = format!("{TEMP}{}", new_id(&*self.outside));
                // 先に記録する。作ってから落ちても、片づけられるように
                self.write_as(&me.key, |tx| {
                    let sql = "INSERT INTO saving VALUES (?, ?, ?, ?, ?, ?, 0, ?)";
                    tx.run(sql, params![name, path, group, id, r.size, r.hash, self.outside.now()])
                })?;
                let temp = dir.join(&name);
                match away(&*self.outside, move || create_temp(&temp)).await? {
                    Ok(file) => (name, file, false),
                    Err(e) => {
                        self.unsave(&name)?;
                        return Err(e);
                    }
                }
            }
        };
        let temp = dir.join(&name);
        let received = async {
            if done {
                return Ok((None, r.hash.clone()));
            }
            let part = self.options.part_bytes;
            let sink = away(&*self.outside, move || resume(&file, size, part)).await??;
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
            if !own && self.store.read(|tx| view(tx, &me.person, group))?.is_none() {
                return Err(Code::NotFound.into());
            }
            let sink = got?;
            let hash = sink.root();
            if sink.to.len != size || (!r.hash.is_empty() && hash != r.hash) {
                return Err(Error(Code::Server));
            }
            Ok((Some(sink), hash))
        };
        let out: Result<Added> = async {
            let (sink, hash) = received.await?;
            if let Some(sink) = sink {
                away(&*self.outside, move || sink.to.flush(false)).await??;
                // 印を付けてから、名前を付ける。付けたあとは、二度と書かない
                let marked = self.write_as(&me.key, |tx| tx.run("UPDATE saving SET done = 1 WHERE temp = ?", [&name]))?;
                if marked == 0 {
                    return Err(Code::Local.into());
                }
            }
            let (from, at) = (temp.clone(), to.clone());
            away(&*self.outside, move || name_it(&from, &at)).await??;
            tell(size);
            Ok(Added { id: id.into(), size, hash })
        }
        .await;
        let gone = match &out {
            Ok(_) => true,
            // 全部消したあとなら、途中のものも残さない
            Err(e) => matches!(e.0, Code::Server | Code::NotFound) || self.store.read(|tx| tx.meta(WIPED))? != wiped,
        };
        let removed = move || std::fs::remove_file(temp).err().is_none_or(|e| e.kind() == ErrorKind::NotFound);
        if gone && away(&*self.outside, removed).await? {
            self.unsave(&name)?;
        }
        out
    }
    fn unsave(&self, temp: &str) -> Result<()> {
        self.store.tx(|tx| tx.run("DELETE FROM saving WHERE temp = ?", [temp])).map(drop)
    }
    /// 開いたときに、要らなくなった書きかけを消す。消すのは、記録にある名前だけで、ほかで受け取っていないもの
    pub(crate) async fn sweep_saving(&self) -> Result<()> {
        let now = self.outside.now();
        let sql = "SELECT temp, path, done, at FROM saving";
        let rows: Vec<(Unsaved, bool, i64)> =
            self.store.read(|tx| tx.all(sql, [], |r| Ok((Unsaved { temp: r.get(0)?, path: r.get(1)? }, r.get(2)?, r.get(3)?))))?;
        let locks = self.store.locks.clone();
        let gone = away(&*self.outside, move || {
            let sweep = |(row, done, at): (Unsaved, bool, i64)| {
                let Ok(Lock::Mine(_lock)) = claim(&locks, &row.path) else { return None };
                let to = path_of(row.path)?;
                let temp = to.parent()?.join(&row.temp);
                let there = std::fs::symlink_metadata(&temp);
                let missing = there.as_ref().is_err_and(|e| e.kind() == ErrorKind::NotFound);
                // 名前を付けたあと、書きかけの名前を消す前に落ちた
                #[cfg(unix)]
                let named = done && there.is_ok_and(|t| std::fs::symlink_metadata(&to).is_ok_and(|n| same(&t, &n)));
                #[cfg(not(unix))]
                let named = done && std::fs::symlink_metadata(&to).is_ok();
                ((missing || named || at <= now - UNSAVED_MS) && discard(&temp)).then_some(row.temp)
            };
            rows.into_iter().filter_map(sweep).collect::<Vec<_>>()
        })
        .await?;
        for temp in gone {
            self.unsave(&temp)?;
        }
        Ok(())
    }
    /// 全部消すときの、書きかけと、戻せなかったファイルと、ロックの片づけ。残ったら false
    pub(crate) async fn forget_folder(&self, saving: Vec<Unsaved>) -> Result<bool> {
        let (left, locks) = (self.store.left.clone(), self.store.locks.clone());
        let (kept, all) = away(&*self.outside, move || {
            let mut kept = Vec::new();
            for row in saving {
                let temp = path_of(row.path.clone()).and_then(|to| Some(to.parent()?.join(&row.temp)));
                if temp.is_some_and(|temp| !discard(&temp)) {
                    kept.push(row);
                }
            }
            let gone = |done: io::Result<()>| done.err().is_none_or(|e| e.kind() == ErrorKind::NotFound);
            let all = gone(std::fs::remove_dir_all(left));
            let _ = std::fs::remove_dir_all(locks);
            (kept, all)
        })
        .await?;
        let all = all && kept.is_empty();
        // 消せなかった書きかけは、名前と場所だけを残して、次に開いたときに消す
        if !kept.is_empty() {
            self.store.tx(|tx| {
                for row in &kept {
                    tx.run("INSERT OR IGNORE INTO saving VALUES (?, ?, '', '', 0, '', 0, 0)", params![row.temp, row.path])?;
                }
                Ok(())
            })?;
        }
        Ok(all)
    }
}

/// [`Cloud::place`] に渡すもの
struct Placing<'a> {
    group: &'a str,
    id: &'a str,
    path: &'a Path,
    hash: &'a FileHash,
    /// ハッシュを計算したファイル
    file: File,
    still: Option<Still<'a>>,
    lock: Option<Arc<File>>,
}

#[cfg(unix)]
fn bytes_of(path: &Path) -> Result<Vec<u8>> {
    Ok(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec())
}
#[cfg(unix)]
fn path_of(bytes: Vec<u8>) -> Option<PathBuf> {
    Some(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes).into())
}
#[cfg(not(unix))]
fn bytes_of(path: &Path) -> Result<Vec<u8>> {
    Ok(path.to_str().ok_or(Code::Invalid)?.as_bytes().to_vec())
}
#[cfg(not(unix))]
fn path_of(bytes: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(bytes).ok().map(Into::into)
}
/// hard_link を試すときの、もう1つの名前
fn probe(temp: &Path) -> PathBuf {
    let mut name = temp.as_os_str().to_owned();
    name.push(".p");
    name.into()
}
/// 書きかけを新しく作る。受け取り終えてから名前を付けられないことがないように、ここで hard_link を試す
fn create_temp(temp: &Path) -> Result<File> {
    let file = crate::store::create(temp)?;
    // ロックを使えない所でも、受け取れるようにする
    let _ = file.try_lock();
    let other = probe(temp);
    if let Err(e) = std::fs::hard_link(temp, &other).and_then(|()| std::fs::remove_file(&other)) {
        let _ = std::fs::remove_file(temp);
        return Err(e.into());
    }
    Ok(file)
}
/// 前の書きかけを開く。続きに使えなければ None。まだだれかが書いていれば `Busy`。
/// そろったものは、名前を付ける前に中身を読み直す。途中のものは、受け取り終わってからハッシュを比べる
fn open_temp(temp: &Path, done: bool, size: u64, part: u64, hash: &str) -> Result<Option<File>> {
    let _ = std::fs::remove_file(probe(temp));
    let there = match std::fs::symlink_metadata(temp) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        there => there?,
    };
    let file = if done {
        // そろったものは、書けるように開かない
        if !there.is_file() || there.len() != size {
            return Ok(None);
        }
        File::open(temp)?
    } else {
        match plain(temp) {
            Err(Error(Code::Invalid)) => return Ok(None),
            file => file?,
        }
    };
    if matches!(file.try_lock(), Err(TryLockError::WouldBlock)) {
        return Err(Code::Busy.into());
    }
    if done {
        // 同じ大きさのまま書き換えられていないか。違えば、ここで閉じて、呼び出し元に消してもらう
        let mut now = FileHash::with_part(part);
        now.read(&mut &file)?;
        if now.root() != hash {
            return Ok(None);
        }
    }
    Ok(Some(file))
}
/// そろった書きかけに、to の名前を付ける。上書きしない
fn name_it(temp: &Path, to: &Path) -> Result<()> {
    match std::fs::hard_link(temp, to) {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(Code::Invalid.into()),
        done => Ok(done?),
    }
}
/// 記録にある書きかけを消す。ロックを取れたときだけ。もう記録が要らなければ true
fn discard(temp: &Path) -> bool {
    let _ = std::fs::remove_file(probe(temp));
    match std::fs::symlink_metadata(temp) {
        // フォルダごと見えないだけかもしれないので、そのときは記録を残す
        Err(e) if e.kind() == ErrorKind::NotFound => temp.parent().is_some_and(Path::is_dir),
        Err(_) => false,
        Ok(there) if there.is_file() => File::open(temp).is_ok_and(|file| file.try_lock().is_ok() && std::fs::remove_file(temp).is_ok()),
        Ok(_) => std::fs::remove_file(temp).is_ok(),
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

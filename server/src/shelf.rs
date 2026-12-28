//! 控えと戻しが読み書きするフォルダ。ネットワーク越しにつないだものかもしれないので、遅い、途中で切れる、書いたのに違う、を前提にする。
//!
//! フォルダを開いたままにせず、1回ごとに開いて閉じる。書いたら、そのつど書き切る。読む前には、手元に残っている写しを捨てて、
//! 本当に書かれているものを読む。
//!
//! 控えの置き場所には、ほかの人も書けるかもしれない。`Folder` はサーバーの側、`Guarded` は控えの側で使う。

use std::ffi::OsStr;
use std::fs::{DirBuilder, File, OpenOptions, hard_link, read_dir, remove_dir, remove_file, rename};
use std::io::{Error, ErrorKind, Result};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{
    Advice, AtFlags, Dir, FileType, Mode, OFlags, Stat, fadvise, fstat, fstatvfs, fsync, mkdirat, openat, renameat, statat, statvfs,
    unlinkat,
};
use rustix::io::Errno;

/// 道の名前は、フォルダの中での場所。区切りは /
pub trait Shelf {
    /// ふつうのファイルだけの、名前と大きさ
    fn list(&self, dir: &str) -> Result<Vec<(String, u64)>>;
    /// 名前と大きさ。なければ None
    fn size(&self, path: &str) -> Result<Option<u64>>;
    /// ちょうど size バイト読む。足りなければ UnexpectedEof
    fn read(&self, path: &str, at: u64, size: usize) -> Result<Vec<u8>>;
    /// なければ作って書き、書き切る
    fn write(&self, path: &str, at: u64, bytes: &[u8]) -> Result<()>;
    /// 別の道で書いたものを、書き切る
    fn sync(&self, path: &str) -> Result<()>;
    /// 名前の変更は、sync_dir を呼ぶまで、停電で失われることがある
    fn rename(&self, from: &str, to: &str) -> Result<()>;
    /// なければ、何もしない
    fn remove(&self, path: &str) -> Result<()>;
    fn make_dir(&self, dir: &str) -> Result<()>;
    /// 空のフォルダを消す
    fn remove_dir(&self, dir: &str) -> Result<()>;
    fn sync_dir(&self, dir: &str) -> Result<()>;
    /// 同じ中身に、もう1つ名前を付ける。サーバーの側でだけ使う
    fn link(&self, from: &str, to: &str) -> Result<()>;
    /// あと何バイト書けるか。分からなければ None
    fn free(&self) -> Result<Option<u64>>;
}

pub struct Folder {
    root: PathBuf,
    /// 何かが進むたびに増える。止まったことに気づくのに使う
    moved: Arc<AtomicU64>,
}
impl Folder {
    pub fn new(root: &Path, moved: Arc<AtomicU64>) -> Folder {
        Folder { root: root.into(), moved }
    }
    fn at(&self, path: &str) -> PathBuf {
        self.moved.fetch_add(1, Ordering::Relaxed);
        if path.is_empty() { self.root.clone() } else { self.root.join(path) }
    }
}
/// 書き切ることを頼めない置き場所では、頼めないままにする。書いたものは、あとで読み直して確認する
fn if_possible(done: Result<()>) -> Result<()> {
    match done {
        Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported | ErrorKind::PermissionDenied) => Ok(()),
        done => done,
    }
}
fn if_there<T>(done: Result<T>, or: T) -> Result<T> {
    match done {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(or),
        done => done,
    }
}

fn read_part(file: &File, at: u64, size: usize) -> Result<Vec<u8>> {
    let mut out = vec![0; size];
    let range = std::num::NonZeroU64::new(size as u64);
    // 頼めない置き場所もある。頼めなくても、読むことはできる
    let forget = || {
        let _ = fadvise(file, at, range, Advice::DontNeed);
    };
    forget();
    file.read_exact_at(&mut out, at)?;
    forget();
    Ok(out)
}

impl Shelf for Folder {
    fn list(&self, dir: &str) -> Result<Vec<(String, u64)>> {
        let mut out = Vec::new();
        for entry in read_dir(self.at(dir))? {
            let entry = entry?;
            // 一覧を取る間に消えたものは、ないことにする
            let Some(meta) = if_there(entry.metadata().map(Some), None)? else { continue };
            if let Some(name) = entry.file_name().to_str().filter(|_| meta.is_file()) {
                out.push((name.into(), meta.len()));
            }
        }
        Ok(out)
    }
    fn size(&self, path: &str) -> Result<Option<u64>> {
        if_there(std::fs::metadata(self.at(path)).map(|m| Some(m.len())), None)
    }
    fn read(&self, path: &str, at: u64, size: usize) -> Result<Vec<u8>> {
        read_part(&File::open(self.at(path))?, at, size)
    }
    fn write(&self, path: &str, at: u64, bytes: &[u8]) -> Result<()> {
        let file = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(self.at(path))?;
        file.write_all_at(bytes, at)?;
        if_possible(file.sync_all())
    }
    fn sync(&self, path: &str) -> Result<()> {
        File::open(self.at(path))?.sync_all()
    }
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        rename(self.at(from), self.at(to))
    }
    fn remove(&self, path: &str) -> Result<()> {
        if_there(remove_file(self.at(path)), ())
    }
    fn make_dir(&self, dir: &str) -> Result<()> {
        DirBuilder::new().recursive(true).mode(0o700).create(self.at(dir))
    }
    fn remove_dir(&self, dir: &str) -> Result<()> {
        if_there(remove_dir(self.at(dir)), ())
    }
    fn sync_dir(&self, dir: &str) -> Result<()> {
        match File::open(self.at(dir)) {
            Ok(dir) => if_possible(dir.sync_all()),
            // フォルダを開けない置き場所もある
            Err(e) => if_possible(Err(e)),
        }
    }
    fn link(&self, from: &str, to: &str) -> Result<()> {
        hard_link(self.at(from), self.at(to))
    }
    fn free(&self) -> Result<Option<u64>> {
        let s = statvfs(self.at("")).map_err(Error::from)?;
        Ok((s.f_blocks > 0).then(|| s.f_bavail.saturating_mul(s.f_frsize)))
    }
}

/// 控えのフォルダに、控えが作らないもの（リンク、名前付きパイプなど）がある
#[derive(Debug)]
struct Strange;
impl std::fmt::Display for Strange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("strange")
    }
}
impl std::error::Error for Strange {}
fn strange() -> Error {
    Error::other(Strange)
}
pub fn is_strange(e: &Error) -> bool {
    e.get_ref().is_some_and(|e| e.is::<Strange>())
}
/// リンクをたどらずに開こうとしたときの失敗
fn refused(e: Errno) -> Error {
    match e {
        // リンク、フォルダであるはずのファイル、ファイルであるはずのフォルダ、読む人のいないパイプやソケット
        Errno::LOOP | Errno::NOTDIR | Errno::ISDIR | Errno::NXIO => strange(),
        e => e.into(),
    }
}
fn type_of(s: &Stat) -> FileType {
    FileType::from_raw_mode(s.st_mode)
}

/// 控えの置き場所。書ける人がほかにもいて、いつ、何を置くか分からない、を前提にする。
///
/// 置き場所そのものまでの道は、置いた人の言うとおりに開く。その下では、途中のフォルダも最後の名前も、リンクをたどらない。
/// 1回ごとに置き場所を開き、開いたフォルダから、名前を1つずつ進む。道の文字を使い直さないので、調べたあとで替えられても、
/// 置き場所の外には出ない。使うのは POSIX にある操作だけで、リンクかどうかは、置き場所の種類によらず、OS が見分ける。
///
/// リンクやパイプを見つけたら、触らずに `is_strange` の失敗を返す
pub struct Guarded {
    root: PathBuf,
    moved: Arc<AtomicU64>,
}
impl Guarded {
    pub fn new(root: &Path, moved: Arc<AtomicU64>) -> Guarded {
        Guarded { root: root.into(), moved }
    }
    fn open_dir(&self, dir: &str) -> Result<File> {
        self.moved.fetch_add(1, Ordering::Relaxed);
        let how = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let mut at = rustix::fs::open(&self.root, how, Mode::empty())?;
        for name in dir.split('/').filter(|name| !name.is_empty()) {
            at = openat(&at, name, how | OFlags::NOFOLLOW, Mode::empty()).map_err(refused)?;
        }
        Ok(at.into())
    }
    /// 入れ物のフォルダと、最後の名前
    fn open_parent<'a>(&self, path: &'a str) -> Result<(File, &'a str)> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        Ok((self.open_dir(dir)?, name))
    }
    /// ふつうのファイルだけを開く。パイプがあっても、相手を待たない
    fn open_file(&self, path: &str, how: OFlags) -> Result<File> {
        let (dir, name) = self.open_parent(path)?;
        let how = how | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
        let file = openat(&dir, name, how, Mode::RUSR | Mode::WUSR).map_err(refused)?;
        if type_of(&fstat(&file)?) == FileType::RegularFile { Ok(file.into()) } else { Err(strange()) }
    }
    fn stat(dir: &File, name: &[u8]) -> Result<Option<Stat>> {
        match statat(dir, OsStr::from_bytes(name), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => Ok(Some(s)),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    /// ふつうのファイルか、何もないか。ほかのものを消したり、上に置いたりしないために見る
    fn only_file(dir: &File, name: &str) -> Result<Option<Stat>> {
        match Guarded::stat(dir, name.as_bytes())? {
            Some(s) if type_of(&s) != FileType::RegularFile => Err(strange()),
            found => Ok(found),
        }
    }
}
impl Shelf for Guarded {
    fn list(&self, dir: &str) -> Result<Vec<(String, u64)>> {
        let dir = self.open_dir(dir)?;
        let mut out = Vec::new();
        for entry in Dir::read_from(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            // 一覧を取る間に消えたものは、ないことにする
            let Some(s) = Guarded::stat(&dir, name)? else { continue };
            match type_of(&s) {
                FileType::RegularFile => {
                    if let Ok(name) = std::str::from_utf8(name) {
                        out.push((name.into(), u64::try_from(s.st_size).unwrap_or(0)));
                    }
                }
                // 置き場所の機械が、自分のために作ることがある。中は見ない
                FileType::Directory => {}
                _ => return Err(strange()),
            }
        }
        Ok(out)
    }
    fn size(&self, path: &str) -> Result<Option<u64>> {
        let Some((dir, name)) = if_there(self.open_parent(path).map(Some), None)? else { return Ok(None) };
        Ok(Guarded::only_file(&dir, name)?.map(|s| u64::try_from(s.st_size).unwrap_or(0)))
    }
    fn read(&self, path: &str, at: u64, size: usize) -> Result<Vec<u8>> {
        read_part(&self.open_file(path, OFlags::RDONLY)?, at, size)
    }
    fn write(&self, path: &str, at: u64, bytes: &[u8]) -> Result<()> {
        let file = self.open_file(path, OFlags::WRONLY | OFlags::CREATE)?;
        file.write_all_at(bytes, at)?;
        if_possible(file.sync_all())
    }
    fn sync(&self, path: &str) -> Result<()> {
        self.open_file(path, OFlags::RDONLY)?.sync_all()
    }
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        let ((from_dir, from), (to_dir, to)) = (self.open_parent(from)?, self.open_parent(to)?);
        Guarded::only_file(&from_dir, from)?;
        Guarded::only_file(&to_dir, to)?;
        renameat(&from_dir, from, &to_dir, to).map_err(refused)
    }
    fn remove(&self, path: &str) -> Result<()> {
        let Some((dir, name)) = if_there(self.open_parent(path).map(Some), None)? else { return Ok(()) };
        if Guarded::only_file(&dir, name)?.is_none() {
            return Ok(());
        }
        if_there(unlinkat(&dir, name, AtFlags::empty()).map_err(refused), ())
    }
    fn make_dir(&self, dir: &str) -> Result<()> {
        let (parent, name) = self.open_parent(dir)?;
        match mkdirat(&parent, name, Mode::RWXU) {
            Ok(()) => Ok(()),
            Err(Errno::EXIST) => match Guarded::stat(&parent, name.as_bytes())? {
                Some(s) if type_of(&s) == FileType::Directory => Ok(()),
                _ => Err(strange()),
            },
            Err(e) => Err(refused(e)),
        }
    }
    fn remove_dir(&self, dir: &str) -> Result<()> {
        let Some((parent, name)) = if_there(self.open_parent(dir).map(Some), None)? else { return Ok(()) };
        if_there(unlinkat(&parent, name, AtFlags::REMOVEDIR).map_err(refused), ())
    }
    fn sync_dir(&self, dir: &str) -> Result<()> {
        if_possible(self.open_dir(dir).and_then(|dir| fsync(&dir).map_err(Error::from)))
    }
    /// 控えの側では使わない
    fn link(&self, _: &str, _: &str) -> Result<()> {
        Err(ErrorKind::Unsupported.into())
    }
    fn free(&self) -> Result<Option<u64>> {
        let s = fstatvfs(self.open_dir("")?).map_err(Error::from)?;
        Ok((s.f_blocks > 0).then(|| s.f_bavail.saturating_mul(s.f_frsize)))
    }
}

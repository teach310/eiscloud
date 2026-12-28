//! 控えと戻しが読み書きするフォルダ。ネットワーク越しにつないだものかもしれないので、遅い、途中で切れる、書いたのに違う、を前提にする。
//!
//! ファイルは開いたままにせず、1回ごとに開いて閉じる。書いたら、そのつど書き切る。読む前には、手元に残っている写しを捨てて、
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

use rustix::fd::AsFd;
use rustix::fs::{
    Advice, AtFlags, CWD, Dir, FileType, Mode, OFlags, Stat, fadvise, fstat, fstatvfs, fsync, mkdirat, openat, renameat, statat, statvfs,
    unlinkat,
};
use rustix::io::Errno;

use crate::disk::is_name;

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
    /// 指定された道の先が、いまも、使っているフォルダか。控えの側でだけ使う
    fn in_place(&self) -> Result<bool> {
        Ok(true)
    }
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

// ---- 控えが作る名前 ----

/// フォルダの印
pub const MARK: &str = "eiscloud-backup";
/// いちばん上にある、1回分の控えのファイル。世代の名前（20300102-030405）と、その終わり
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Made {
    List,
    Db,
    /// 外した世代の一覧
    Bad,
    /// 書きかけ
    Half,
}
/// 控えが、いちばん上に作る名前か。ちょうど同じ形のものだけを、控えのものとして数え、片づける
pub fn made(name: &str) -> Option<(&str, Made)> {
    if name.strip_suffix(".part") == Some(MARK) {
        return Some((MARK, Made::Half));
    }
    let (stem, end) = name.split_once('.')?;
    let shaped = stem.len() == 15 && stem.bytes().enumerate().all(|(n, b)| if n == 8 { b == b'-' } else { b.is_ascii_digit() });
    let kind = match end {
        "list" => Made::List,
        "db" => Made::Db,
        "bad" => Made::Bad,
        "list.part" | "db.part" => Made::Half,
        _ => return None,
    };
    shaped.then_some((stem, kind))
}
/// 控えが files/ に作る名前か。2つ目は、書きかけか
pub fn made_file(name: &str) -> Option<(&str, bool)> {
    let (stem, half) = name.strip_suffix(".part").map_or((name, false), |stem| (stem, true));
    is_name(stem).then_some((stem, half))
}
/// そこにあるはずの種類。控えが作らない名前なら None
fn expected(dir: &str, name: &str) -> Option<FileType> {
    match dir {
        "" if name == "files" => Some(FileType::Directory),
        "" => (name == MARK || made(name).is_some()).then_some(FileType::RegularFile),
        _ => made_file(name).map(|_| FileType::RegularFile),
    }
}

/// 控えのフォルダにあった、控えが作らないもの（リンク、名前付きパイプなど）や、ファイルであるはずの所のフォルダ
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Odd {
    /// 控えのフォルダの中での場所。だれが付けた名前か分からないので、画面を変える文字などは、記号に直してある
    pub path: String,
    pub kind: &'static str,
}
impl std::fmt::Display for Odd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.kind, self.path)
    }
}
impl std::error::Error for Odd {}
/// 見慣れないものがあったための失敗なら、それ
pub fn odd(e: &Error) -> Option<&Odd> {
    e.get_ref()?.downcast_ref()
}
fn type_of(s: &Stat) -> FileType {
    FileType::from_raw_mode(s.st_mode)
}
fn strange(path: &str, found: Option<FileType>) -> Error {
    let kind = match found {
        Some(FileType::Symlink) => "link",
        Some(FileType::Directory) => "folder",
        Some(FileType::RegularFile) => "file",
        Some(FileType::Fifo) => "pipe",
        Some(FileType::Socket) => "socket",
        Some(FileType::CharacterDevice | FileType::BlockDevice) => "device",
        _ => "other",
    };
    Error::other(Odd { path: path.escape_debug().to_string(), kind })
}
/// dir の中の name（控えのフォルダからは path）を、リンクをたどらずに開こうとしたときの失敗
fn refused(e: Errno, dir: impl AsFd, name: &str, path: &str) -> Error {
    match e {
        // リンク、フォルダであるはずのファイル、ファイルであるはずのフォルダ、読む人のいないパイプやソケット
        Errno::LOOP | Errno::NOTDIR | Errno::ISDIR | Errno::NXIO => {
            strange(path, statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).ok().map(|s| type_of(&s)))
        }
        e => e.into(),
    }
}

/// 装置と、その中での番号。道の文字によらず、同じフォルダかを決める
type Same = (u64, u64);
#[expect(clippy::unnecessary_cast, reason = "OS によって型が違う")]
fn same(s: &Stat) -> Same {
    (s.st_dev as u64, s.st_ino as u64)
}
/// 開いたフォルダ at から path へ進んだ先と、その外側のフォルダ全部
fn upward(at: impl AsFd, path: &Path, moved: &AtomicU64) -> Result<Vec<Same>> {
    let mut path = path.to_owned();
    let mut out = Vec::new();
    loop {
        moved.fetch_add(1, Ordering::Relaxed);
        let here = same(&statat(&at, &path, AtFlags::empty())?);
        // いちばん外側の .. は、自分になる
        if out.last() == Some(&here) {
            return Ok(out);
        }
        out.push(here);
        path.push("..");
    }
}

/// 控えの置き場所。書ける人がほかにもいて、いつ、何を置くか分からない、を前提にする。
///
/// 置き場所そのものまでの道は、置いた人の言うとおりに、はじめに1回だけ開く。そのあとは、終わりまで、開いたフォルダから、
/// 名前を1つずつ進む。その下では、途中のフォルダも最後の名前も、リンクをたどらない。道の文字を使い直さないので、
/// 調べたあとで置き場所そのものを替えられても、外には出ない。つないだ先が切れて使えなくなったら、開き直さずに失敗にする。
/// 使うのは POSIX にある操作だけで、リンクかどうかは、置き場所の種類によらず、OS が見分ける。
///
/// リンクやパイプを見つけたら、触らずに `odd` の失敗を返す
pub struct Guarded {
    root: File,
    /// 指定された道。開き直すのには使わない。`in_place` で比べるだけ
    path: PathBuf,
    moved: Arc<AtomicU64>,
}
impl Guarded {
    /// data は、サーバーのデータのフォルダ。開いたものが、そのどれかか、その中か外側なら、使わずに None を返す。
    /// data がまだなければ、作ることになる場所で見る
    pub fn open(root: &Path, data: &[&Path], moved: Arc<AtomicU64>) -> Result<Option<Guarded>> {
        moved.fetch_add(1, Ordering::Relaxed);
        let path = root.to_owned();
        let root = File::from(rustix::fs::open(root, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?);
        let above = upward(&root, Path::new("."), &moved)?;
        for data in data {
            let data = std::path::absolute(data)?;
            for near in data.ancestors() {
                let found = match upward(CWD, near, &moved) {
                    Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => continue,
                    found => found?,
                };
                if above.first().is_some_and(|root| found.contains(root))
                    || (near == data && above.iter().any(|a| found.first() == Some(a)))
                {
                    return Ok(None);
                }
                break;
            }
        }
        Ok(Some(Guarded { root, path, moved }))
    }
    /// path にあるファイルが、この置き場所の中にあるか
    pub fn holds(&self, path: &Path) -> Result<bool> {
        let path = path.canonicalize()?;
        let root = same(&fstat(&self.root)?);
        Ok(path.parent().map_or(Ok(Vec::new()), |dir| upward(CWD, dir, &self.moved))?.contains(&root))
    }
    fn open_dir(&self, dir: &str) -> Result<File> {
        self.moved.fetch_add(1, Ordering::Relaxed);
        let how = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let mut at = openat(&self.root, ".", how, Mode::empty())?;
        for name in dir.split('/').filter(|name| !name.is_empty()) {
            at = openat(&at, name, how | OFlags::NOFOLLOW, Mode::empty()).map_err(|e| refused(e, &at, name, dir))?;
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
        let file = openat(&dir, name, how, Mode::RUSR | Mode::WUSR).map_err(|e| refused(e, &dir, name, path))?;
        match type_of(&fstat(&file)?) {
            FileType::RegularFile => Ok(file.into()),
            found => Err(strange(path, Some(found))),
        }
    }
    fn stat(dir: &File, name: &[u8]) -> Result<Option<Stat>> {
        match statat(dir, OsStr::from_bytes(name), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => Ok(Some(s)),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    /// dir の中の name が、ふつうのファイルか、何もないか。ほかのものを消したり、上に置いたりしないために見る
    fn only_file(dir: &File, name: &str, path: &str) -> Result<Option<Stat>> {
        match Guarded::stat(dir, name.as_bytes())? {
            Some(s) if type_of(&s) != FileType::RegularFile => Err(strange(path, Some(type_of(&s)))),
            found => Ok(found),
        }
    }
}
impl Shelf for Guarded {
    fn list(&self, dir: &str) -> Result<Vec<(String, u64)>> {
        let open = self.open_dir(dir)?;
        let mut out = Vec::new();
        for entry in Dir::read_from(&open)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            // 一覧を取る間に消えたものは、ないことにする
            let Some(s) = Guarded::stat(&open, name)? else { continue };
            let (name, found) = (String::from_utf8_lossy(name), type_of(&s));
            match (found, expected(dir, &name)) {
                // 控えの名前なのに、ファイルとフォルダが入れ替わっている
                (found, Some(kind)) if found != kind => {}
                (FileType::RegularFile, _) => {
                    out.push((name.into_owned(), u64::try_from(s.st_size).unwrap_or(0)));
                    continue;
                }
                // 知らないフォルダは、置き場所の機械が、自分のために作ることがある。中は見ない
                (FileType::Directory, _) => continue,
                _ => {}
            }
            return Err(strange(&if dir.is_empty() { name.into_owned() } else { format!("{dir}/{name}") }, Some(found)));
        }
        Ok(out)
    }
    fn size(&self, path: &str) -> Result<Option<u64>> {
        let Some((dir, name)) = if_there(self.open_parent(path).map(Some), None)? else { return Ok(None) };
        Ok(Guarded::only_file(&dir, name, path)?.map(|s| u64::try_from(s.st_size).unwrap_or(0)))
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
        let ((from_dir, from_name), (to_dir, to_name)) = (self.open_parent(from)?, self.open_parent(to)?);
        Guarded::only_file(&from_dir, from_name, from)?;
        Guarded::only_file(&to_dir, to_name, to)?;
        renameat(&from_dir, from_name, &to_dir, to_name).map_err(|e| refused(e, &to_dir, to_name, to))
    }
    fn remove(&self, path: &str) -> Result<()> {
        let Some((dir, name)) = if_there(self.open_parent(path).map(Some), None)? else { return Ok(()) };
        if Guarded::only_file(&dir, name, path)?.is_none() {
            return Ok(());
        }
        if_there(unlinkat(&dir, name, AtFlags::empty()).map_err(|e| refused(e, &dir, name, path)), ())
    }
    fn make_dir(&self, dir: &str) -> Result<()> {
        let (parent, name) = self.open_parent(dir)?;
        match mkdirat(&parent, name, Mode::RWXU) {
            Ok(()) => Ok(()),
            Err(Errno::EXIST) => match Guarded::stat(&parent, name.as_bytes())? {
                Some(s) if type_of(&s) == FileType::Directory => Ok(()),
                found => Err(strange(dir, found.map(|s| type_of(&s)))),
            },
            Err(e) => Err(refused(e, &parent, name, dir)),
        }
    }
    fn remove_dir(&self, dir: &str) -> Result<()> {
        let Some((parent, name)) = if_there(self.open_parent(dir).map(Some), None)? else { return Ok(()) };
        if_there(unlinkat(&parent, name, AtFlags::REMOVEDIR).map_err(|e| refused(e, &parent, name, dir)), ())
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
    fn in_place(&self) -> Result<bool> {
        self.moved.fetch_add(1, Ordering::Relaxed);
        match statat(CWD, &self.path, AtFlags::empty()) {
            Ok(found) => Ok(same(&found) == same(&fstat(&self.root)?)),
            // なくなったか、途中がフォルダでなくなった
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Made, made, made_file};

    #[test]
    fn 控えが作る名前だけを_控えのものとみなす() {
        for (name, want) in [
            ("20300102-030405.list", Some(Made::List)),
            ("20300102-030405.db", Some(Made::Db)),
            ("20300102-030405.bad", Some(Made::Bad)),
            ("20300102-030405.list.part", Some(Made::Half)),
            ("20300102-030405.db.part", Some(Made::Half)),
            ("eiscloud-backup.part", Some(Made::Half)),
            ("eiscloud-backup", None),
            ("eiscloud.db", None),
            ("x.list", None),
            ("x.part", None),
            ("20300102-030405", None),
            ("20300102-030405.db-wal", None),
            ("20300102-030405.bad.part", None),
            ("20300102-030405.db.part.part", None),
            ("20300102-0304050.db", None),
            ("20300102_030405.db", None),
            ("2030010２-0304.db", None),
            (" 20300102-030405.db", None),
        ] {
            assert_eq!(made(name).map(|(_, kind)| kind), want, "{name}");
        }
        let id = "0123456789abcdef".repeat(2);
        assert_eq!(made_file(&id), Some((&*id, false)));
        assert_eq!(made_file(&format!("{id}.part")), Some((&*id, true)));
        for name in
            [id.to_uppercase(), format!("{}.part", id.to_uppercase()), format!("+{}", &id[1..]), format!("{id}.db"), format!("{id}0")]
        {
            assert_eq!(made_file(&name), None, "{name}");
        }
    }
}

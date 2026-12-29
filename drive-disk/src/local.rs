//! ディスクの口の本物。
//!
//! どの操作も、そろえるフォルダを道から開き直し、番号が同じことを見てから、中へ1段ずつ開いて進む。
//! 途中がリンクか、別のディスクなら、そこで止まる。開いたままにしないのは、フォルダがほかへ移されたあとに、
//! 移った先へ書かないため。
//!
//! 付け替えは、「あれば失敗する」ものと「2つを入れ替える」ものだけを使う。ふつうの rename（上書き）は使わない。
//! 使えないディスクでは、代わりのことをせずに [`io::ErrorKind::Unsupported`] を返す。

use eisdrive::Hash;
use eisdrive::gate::Root;
use eisdrive::name::{ignored, key};
use eisdrive::ports::{Disk, Part};
use eisdrive::state::{Entry, Scan, Sort, Stat};
use rustix::fd::OwnedFd;
use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, RenameFlags, Timespec, Timestamps, fchmod, fstat, fsync, futimens, mkdirat, openat,
    renameat_with, statat, unlinkat,
};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// そろえるフォルダの中の、eisdrive の場所
pub const OWN: &str = ".eisdrive";
const CHUNK: usize = 256 << 10;

/// `.eisdrive/` の中の道
pub fn own(part: Part, name: &str) -> PathBuf {
    let part = match part {
        Part::New => "new",
        Part::Old => "old",
    };
    [OWN, part, name].iter().collect()
}

#[derive(Debug)]
pub struct LocalDisk {
    path: PathBuf,
    /// 開いたときの、ディスクとフォルダの番号
    at: (u64, u64),
    /// これだけ変わっていなければ、書き終わったとみなす（ミリ秒）
    pub quiet: i64,
    /// 試験用：この番号のフォルダは、別のディスクとみなす
    #[cfg(test)]
    mounted: Option<u64>,
}

/// 道の置き場所
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    /// 本人のもの
    User,
    /// `.eisdrive/new/` と `.eisdrive/old/` の中の1つ
    Own,
}

fn refused(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

/// 相対の道を、名前に分ける
fn names(path: &Path) -> io::Result<Vec<&OsStr>> {
    // `components` は、途中の `.` や重なった `/` を黙って捨てる。そのままの形でないものは断る
    let parts: Vec<&OsStr> = path
        .components()
        .map(|c| match c {
            Component::Normal(name) => Ok(name),
            _ => Err(refused("フォルダの中の道ではない")),
        })
        .collect::<io::Result<_>>()?;
    let same = parts.iter().map(|p| p.as_bytes()).collect::<Vec<_>>().join(&b'/') == path.as_os_str().as_bytes();
    if parts.is_empty() || !same {
        return Err(refused("フォルダの中の道ではない"));
    }
    Ok(parts)
}

fn is_own_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|n| key(n) == OWN)
}

fn side(path: &Path) -> io::Result<Side> {
    let parts = names(path)?;
    if !is_own_name(parts[0]) {
        return Ok(Side::User);
    }
    let inside = parts.len() == 3 && parts[0] == OWN && (parts[1] == "new" || parts[1] == "old");
    if inside { Ok(Side::Own) } else { Err(refused(".eisdrive の中の、触らない所")) }
}

fn must(path: &Path, want: Side) -> io::Result<()> {
    if side(path)? == want { Ok(()) } else { Err(refused("この操作には使えない道")) }
}

#[allow(clippy::unnecessary_cast)] // 型は OS で違う
fn stat_of(s: &rustix::fs::Stat) -> (Sort, Stat) {
    let ms = |sec: i64, nsec: i64| sec.saturating_mul(1000).saturating_add(nsec / 1_000_000);
    let sort = match FileType::from_raw_mode(s.st_mode) {
        FileType::RegularFile => Sort::File,
        FileType::Directory => Sort::Dir,
        FileType::Symlink => Sort::Link,
        _ => Sort::Other,
    };
    let stat = Stat {
        ino: s.st_ino as u64,
        // フォルダの大きさは、ディスクごとに違い、意味がない
        size: if sort == Sort::Dir { 0 } else { s.st_size as u64 },
        mtime: ms(s.st_mtime as i64, s.st_mtime_nsec as i64),
        ctime: ms(s.st_ctime as i64, s.st_ctime_nsec as i64),
    };
    (sort, stat)
}

#[allow(clippy::unnecessary_cast)]
fn device(s: &rustix::fs::Stat) -> u64 {
    s.st_dev as u64
}

const DIR: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);
/// パイプを開いて待たないように、NONBLOCK を付ける
const FILE: OFlags = OFlags::RDONLY.union(OFlags::NOFOLLOW).union(OFlags::NONBLOCK).union(OFlags::CLOEXEC);

fn flush(file: &File) -> io::Result<()> {
    // macOS の fsync は、ディスクの中の控えまでは書き切らない
    #[cfg(target_vendor = "apple")]
    if rustix::fs::fcntl_fullfsync(file).is_ok() {
        return Ok(());
    }
    Ok(fsync(file)?)
}

/// 読みながら、ハッシュを出す
fn digest(from: &mut dyn Read, mut to: Option<&mut File>) -> io::Result<Hash> {
    let mut sha = Sha256::new();
    let mut chunk = vec![0; CHUNK];
    loop {
        match from.read(&mut chunk) {
            Ok(0) => return Ok(sha.finalize().into()),
            Ok(n) => {
                sha.update(&chunk[..n]);
                if let Some(to) = to.as_mut() {
                    to.write_all(&chunk[..n])?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl LocalDisk {
    /// ふつうのフォルダ（リンクではない）を、そろえるフォルダとして開く。何も作らない
    pub fn open(path: &Path) -> io::Result<LocalDisk> {
        if !path.is_absolute() {
            return Err(refused("そろえるフォルダは、絶対の道で指す"));
        }
        let s = fstat(openat(CWD, path, DIR, Mode::empty())?)?;
        Ok(LocalDisk {
            path: path.into(),
            at: (device(&s), stat_of(&s).1.ino),
            quiet: 2000,
            #[cfg(test)]
            mounted: None,
        })
    }

    /// `.eisdrive/` と、その中の置き場を作る。はじめにつなぐときに呼ぶ
    pub fn prepare(&self) -> io::Result<()> {
        let root = self.top()?;
        let make = |at: &OwnedFd, name: &str| -> io::Result<OwnedFd> {
            match mkdirat(at, name, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
            self.step(at, OsStr::new(name))
        };
        let dir = make(&root, OWN)?;
        make(&dir, "new")?;
        make(&dir, "old")?;
        fsync(&dir)?;
        Ok(fsync(&root)?)
    }

    fn top(&self) -> io::Result<OwnedFd> {
        let dir = openat(CWD, &self.path, DIR, Mode::empty())?;
        let s = fstat(&dir)?;
        if (device(&s), stat_of(&s).1.ino) != self.at {
            return Err(io::Error::other("そろえるフォルダが、別のものに替わった"));
        }
        Ok(dir)
    }

    fn elsewhere(&self, s: &rustix::fs::Stat) -> bool {
        #[cfg(test)]
        if self.mounted == Some(stat_of(s).1.ino) {
            return true;
        }
        device(s) != self.at.0
    }

    /// 1段だけ中へ
    fn step(&self, at: &OwnedFd, name: &OsStr) -> io::Result<OwnedFd> {
        // リンクを開こうとしたときの返事は、OS で違う
        let dir = openat(at, name, DIR, Mode::empty()).map_err(|e| if e == Errno::LOOP { Errno::NOTDIR } else { e })?;
        if self.elsewhere(&fstat(&dir)?) {
            return Err(io::Error::new(io::ErrorKind::CrossesDevices, "別のディスク"));
        }
        Ok(dir)
    }

    fn walk(&self, parts: &[&OsStr]) -> io::Result<OwnedFd> {
        parts.iter().try_fold(self.top()?, |at, name| self.step(&at, name))
    }

    /// 入っているフォルダと、名前
    fn parent<'p>(&self, path: &'p Path) -> io::Result<(OwnedFd, &'p OsStr)> {
        let parts = names(path)?;
        let (last, up) = parts.split_last().ok_or_else(|| refused("道が空"))?;
        Ok((self.walk(up)?, last))
    }

    /// 空の道は、そろえるフォルダ
    fn dir(&self, path: &Path) -> io::Result<OwnedFd> {
        if path.as_os_str().is_empty() { self.top() } else { self.walk(&names(path)?) }
    }

    fn lstat(at: &OwnedFd, name: &OsStr) -> io::Result<Option<rustix::fs::Stat>> {
        match statat(at, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => Ok(Some(s)),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn there(&self, path: &Path) -> io::Result<Stat> {
        let (dir, name) = self.parent(path)?;
        let s = Self::lstat(&dir, name)?.ok_or(io::ErrorKind::NotFound)?;
        Ok(stat_of(&s).1)
    }

    fn regular(&self, path: &Path) -> io::Result<(File, Stat)> {
        let (dir, name) = self.parent(path)?;
        let file = File::from(openat(&dir, name, FILE, Mode::empty())?);
        let s = fstat(&file)?;
        let (sort, stat) = stat_of(&s);
        if sort != Sort::File || self.elsewhere(&s) {
            return Err(refused("ふつうのファイルではない"));
        }
        Ok((file, stat))
    }

    fn relink(&self, from: &Path, to: &Path, flags: RenameFlags) -> io::Result<()> {
        let (a, x) = self.parent(from)?;
        let (b, y) = self.parent(to)?;
        renameat_with(&a, x, &b, y, flags).map_err(|e| match e {
            // NOTSUP と OPNOTSUPP は、OS によって同じ数
            e if [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&e) => {
                io::Error::new(io::ErrorKind::Unsupported, "このディスクでは、上書きしない付け替えか、入れ替えができない")
            }
            e => e.into(),
        })
    }

    fn read_names(dir: OwnedFd) -> io::Result<Vec<OsString>> {
        let mut out = Vec::new();
        for entry in Dir::read_from(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                out.push(OsStr::from_bytes(name).to_owned());
            }
        }
        out.sort();
        Ok(out)
    }

    fn mark(&self) -> Option<(u64, u64)> {
        let (mut file, stat) = self.regular(&Path::new(OWN).join("id")).ok()?;
        if stat.size > 100 {
            return None;
        }
        let mut text = String::new();
        file.read_to_string(&mut text).ok()?;
        let (id, count) = text.trim().split_once(' ')?;
        Some((id.parse().ok()?, count.parse().ok()?))
    }

    /// `up` の中身を一覧に足す。読めなければ false
    fn scan_dir(&self, dir: OwnedFd, up: Option<usize>, out: &mut Scan) -> bool {
        let Ok(at) = dir.try_clone() else { return false };
        let Ok(list) = Self::read_names(dir) else { return false };
        let present: HashSet<&OsStr> = list.iter().map(OsString::as_os_str).collect();
        let now = now();
        let mut found = Vec::new();
        for name in &list {
            if up.is_none() && is_own_name(name) {
                continue;
            }
            let s = match Self::lstat(&at, name) {
                Ok(Some(s)) => s,
                // 一覧を取る間に消えた
                Ok(None) => continue,
                // 1つでも見えないものがあれば、フォルダごと読めないことにする
                Err(_) => return false,
            };
            let (sort, stat) = stat_of(&s);
            let text = name.to_str();
            let locked =
                text.is_some_and(|n| [format!("~${n}"), format!(".~lock.{n}#")].iter().any(|lock| present.contains(OsStr::new(lock))));
            let entry = Entry {
                up,
                name: text.map(str::to_string),
                sort,
                stat,
                exec: (sort == Sort::File).then_some(s.st_mode & 0o100 != 0),
                hash: None,
                calm: (now - stat.ctime).abs() >= self.quiet,
                locked,
                unread: sort == Sort::Dir && self.elsewhere(&s),
            };
            found.push((name, entry));
        }
        for (name, entry) in found {
            let inside = entry.sort == Sort::Dir && !entry.unread;
            let index = out.len();
            out.push(entry);
            if inside {
                let read = self.step(&at, name).is_ok_and(|child| self.scan_dir(child, Some(index), out));
                out[index].unread = !read;
            }
        }
        true
    }
}

impl Disk for LocalDisk {
    fn root(&self) -> io::Result<Root> {
        let s = match statat(CWD, &self.path, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => s,
            Err(Errno::NOENT | Errno::NOTDIR) => return Ok(Root { there: false, device: 0, ino: 0, mark: None, empty: true }),
            Err(e) => return Err(e.into()),
        };
        let (sort, stat) = stat_of(&s);
        let there = sort == Sort::Dir;
        let same = there && (device(&s), stat.ino) == self.at;
        let mut empty = true;
        if same {
            let dir = self.top()?;
            let at = dir.try_clone()?;
            for name in Self::read_names(dir)? {
                if name.to_str().is_some_and(ignored) {
                    continue;
                }
                let kind = Self::lstat(&at, &name)?.map(|s| stat_of(&s).0);
                empty &= !matches!(kind, Some(Sort::File | Sort::Dir));
            }
        }
        Ok(Root { there, device: device(&s), ino: stat.ino, mark: if same { self.mark() } else { None }, empty })
    }

    fn stat(&self, path: &Path) -> io::Result<Option<(Sort, Stat)>> {
        let (dir, name) = match self.parent(path) {
            Ok(found) => found,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(Self::lstat(&dir, name)?.map(|s| stat_of(&s)))
    }

    fn list(&self, dir: &Path) -> io::Result<Option<Vec<OsString>>> {
        match self.dir(dir).and_then(Self::read_names) {
            Ok(names) => Ok(Some(names)),
            Err(e) if matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::CrossesDevices) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn scan(&self) -> io::Result<Scan> {
        let mut out = Scan::new();
        if !self.scan_dir(self.top()?, None, &mut out) {
            return Err(io::Error::other("そろえるフォルダを読めない"));
        }
        Ok(out)
    }

    fn hash(&self, path: &Path) -> io::Result<Option<(Hash, Stat)>> {
        let (mut file, before) = self.regular(path)?;
        let hash = digest(&mut file, None)?;
        let after = stat_of(&fstat(&file)?).1;
        // 読む間に、同じ道が別のファイルに替わったかもしれない
        let named = self.stat(path)?.map(|(_, stat)| stat);
        Ok((before == after && named == Some(after)).then_some((hash, after)))
    }

    fn create(&self, new: &Path, from: &mut dyn Read, mtime: i64, exec: bool) -> io::Result<(Hash, Stat)> {
        must(new, Side::Own)?;
        let (dir, name) = self.parent(new)?;
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mode = Mode::from_raw_mode(if exec { 0o777 } else { 0o666 });
        let mut file = File::from(openat(&dir, name, flags, mode)?);
        let hash = digest(from, Some(&mut file))?;
        let time = Timespec { tv_sec: mtime.div_euclid(1000) as _, tv_nsec: (mtime.rem_euclid(1000) * 1_000_000) as _ };
        futimens(&file, &Timestamps { last_access: time, last_modification: time })?;
        flush(&file)?;
        fsync(&dir)?;
        Ok((hash, stat_of(&fstat(&file)?).1))
    }

    fn keep_mode(&self, new: &Path, like: &Path, exec: bool) -> io::Result<()> {
        must(new, Side::Own)?;
        let (dir, name) = self.parent(like)?;
        let Some(old) = Self::lstat(&dir, name)?.filter(|s| stat_of(s).0 == Sort::File) else { return Ok(()) };
        let mut mode = Mode::from_raw_mode(old.st_mode) & (Mode::RWXU | Mode::RWXG | Mode::RWXO);
        let run = Mode::XUSR | Mode::XGRP | Mode::XOTH;
        if !exec {
            mode.remove(run);
        } else if !mode.contains(Mode::XUSR) {
            // 読める人だけが、実行できる
            mode |= Mode::XUSR;
            mode.set(Mode::XGRP, mode.contains(Mode::RGRP));
            mode.set(Mode::XOTH, mode.contains(Mode::ROTH));
        }
        let (file, _) = self.regular(new)?;
        fchmod(&file, mode)?;
        flush(&file)
    }

    fn make_dir(&self, path: &Path) -> io::Result<Stat> {
        must(path, Side::User)?;
        let (dir, name) = self.parent(path)?;
        mkdirat(&dir, name, Mode::from_raw_mode(0o777))?;
        fsync(&dir)?;
        self.there(path)
    }

    fn discard(&self, part: Part, name: &str) -> io::Result<()> {
        let path = own(part, name);
        must(&path, Side::Own)?;
        let (dir, name) = self.parent(&path)?;
        match unlinkat(&dir, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn sync(&self, dir: &Path) -> io::Result<()> {
        Ok(fsync(self.dir(dir)?)?)
    }

    fn full(&self, path: &Path) -> io::Result<PathBuf> {
        must(path, Side::User)?;
        self.parent(path)?;
        Ok(self.path.join(path))
    }

    fn place(&self, new: &Path, to: &Path) -> io::Result<Stat> {
        must(new, Side::Own)?;
        must(to, Side::User)?;
        self.relink(new, to, RenameFlags::NOREPLACE)?;
        self.there(to)
    }

    fn swap(&self, new: &Path, to: &Path) -> io::Result<Stat> {
        must(new, Side::Own)?;
        must(to, Side::User)?;
        self.relink(new, to, RenameFlags::EXCHANGE)?;
        self.there(new)
    }

    /// 本人のものどうしか、`.eisdrive/` の中どうしだけ
    fn rename(&self, from: &Path, to: &Path) -> io::Result<Stat> {
        if side(from)? != side(to)? {
            return Err(refused("本人のものと .eisdrive の間は、名前の変更では動かさない"));
        }
        // 自分の中へは動かせない。ディスクの「できない」と取り違えない
        if to != from && to.starts_with(from) {
            return Err(refused("フォルダを、自分の中へは動かせない"));
        }
        self.relink(from, to, RenameFlags::NOREPLACE)?;
        self.there(to)
    }

    fn clone_file(&self, from: &Path, to: &Path) -> io::Result<Option<Stat>> {
        must(to, Side::Own)?;
        let (source, _) = self.regular(from)?;
        let (dir, name) = self.parent(to)?;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let target = openat(&dir, name, flags, Mode::RUSR | Mode::WUSR)?;
            if let Err(e) = rustix::fs::ioctl_ficlone(&target, &source) {
                unlinkat(&dir, name, AtFlags::empty())?;
                return match e {
                    Errno::OPNOTSUPP | Errno::NOTTY | Errno::XDEV | Errno::INVAL => Ok(None),
                    e => Err(e.into()),
                };
            }
        }
        #[cfg(target_vendor = "apple")]
        if let Err(e) = rustix::fs::fclonefileat(&source, &dir, name, rustix::fs::CloneFlags::NOFOLLOW) {
            return match e {
                Errno::NOTSUP | Errno::XDEV => Ok(None),
                e => Err(e.into()),
            };
        }
        self.there(to).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_disk_is_unread() {
        let root = std::env::temp_dir().join(format!("eisdrive-disk-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("mount/deep")).unwrap();
        std::fs::write(root.join("mount/a.txt"), "a").unwrap();
        let mut disk = LocalDisk::open(&root).unwrap();
        disk.mounted = Some(disk.stat(Path::new("mount")).unwrap().unwrap().1.ino);
        let scan = disk.scan().unwrap();
        assert_eq!(scan.len(), 1);
        assert!(scan[0].unread);
        assert_eq!(disk.list(Path::new("mount")).unwrap(), None);
        assert_eq!(disk.hash(Path::new("mount/a.txt")).unwrap_err().kind(), io::ErrorKind::CrossesDevices);
        assert!(disk.make_dir(Path::new("mount/new")).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}

//! 表の列に分けないもの（文字の一覧、「これからすること」）の、バイトの形。
//! 形を変えたら `VERSION` を上げる。読めない所が1つでもあれば、全体をエラーにする

use std::path::{Path, PathBuf};

use eisdrive::Hash;
use eisdrive::plan::Before;
use eisdrive::state::Stat;
use eisdrive_disk::write::{Staged, Step};

use crate::error::{Error, Result};

#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u64(v.len() as u64);
        self.0.extend_from_slice(v);
    }
    fn str(&mut self, v: &str) {
        self.bytes(v.as_bytes());
    }
    fn path(&mut self, v: &Path) -> Result<()> {
        self.bytes(path_bytes(v)?);
        Ok(())
    }
    fn hash(&mut self, v: Option<Hash>) {
        self.u8(v.is_some().into());
        if let Some(hash) = v {
            self.0.extend_from_slice(&hash);
        }
    }
    fn stat(&mut self, v: Stat) {
        self.u64(v.ino);
        self.u64(v.size);
        self.i64(v.mtime);
        self.i64(v.ctime);
    }
    fn before(&mut self, v: &Before) {
        self.stat(v.stat);
        self.hash(v.hash);
    }
    fn staged(&mut self, v: &Staged) {
        self.str(&v.name);
        self.0.extend_from_slice(&v.hash);
        self.stat(v.stat);
        self.u8(v.exec.into());
    }
}

struct In<'a>(&'a [u8]);

impl In<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(Error::Corrupt)?;
        self.0 = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Error::Corrupt)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(u8::from_le_bytes(self.array()?))
    }
    fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Corrupt),
        }
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }
    fn bytes(&mut self) -> Result<&[u8]> {
        let n = usize::try_from(self.u64()?).map_err(|_| Error::Corrupt)?;
        self.take(n)
    }
    fn string(&mut self) -> Result<String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| Error::Corrupt)
    }
    fn path(&mut self) -> Result<PathBuf> {
        path_from(self.bytes()?)
    }
    fn hash(&mut self) -> Result<Option<Hash>> {
        Ok(if self.bool()? { Some(self.array()?) } else { None })
    }
    fn stat(&mut self) -> Result<Stat> {
        Ok(Stat { ino: self.u64()?, size: self.u64()?, mtime: self.i64()?, ctime: self.i64()? })
    }
    fn before(&mut self) -> Result<Before> {
        Ok(Before { stat: self.stat()?, hash: self.hash()? })
    }
    fn staged(&mut self) -> Result<Staged> {
        Ok(Staged { name: self.string()?, hash: self.array()?, stat: self.stat()?, exec: self.bool()? })
    }
    fn end(&self) -> Result<()> {
        if self.0.is_empty() { Ok(()) } else { Err(Error::Corrupt) }
    }
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Result<&[u8]> {
    Ok(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))
}
#[cfg(unix)]
fn path_from(bytes: &[u8]) -> Result<PathBuf> {
    Ok(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes).into())
}
#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Result<&[u8]> {
    path.to_str().map(str::as_bytes).ok_or(Error::Path)
}
#[cfg(not(unix))]
fn path_from(bytes: &[u8]) -> Result<PathBuf> {
    std::str::from_utf8(bytes).map(PathBuf::from).map_err(|_| Error::Corrupt)
}

pub(crate) fn strings<'a>(list: impl IntoIterator<Item = &'a String>) -> Vec<u8> {
    let mut out = Out::default();
    for s in list {
        out.str(s);
    }
    out.0
}

pub(crate) fn read_strings(bytes: &[u8]) -> Result<Vec<String>> {
    let mut at = In(bytes);
    let mut out = Vec::new();
    while !at.0.is_empty() {
        out.push(at.string()?);
    }
    Ok(out)
}

pub(crate) fn step(step: &Step) -> Result<Vec<u8>> {
    let mut o = Out::default();
    match step {
        Step::Place { file, to } => {
            o.u8(1);
            o.staged(file);
            o.path(to)?;
        }
        Step::Replace { file, to, before } => {
            o.u8(2);
            o.staged(file);
            o.path(to)?;
            o.before(before);
        }
        Step::Move { from, to, before } => {
            o.u8(3);
            o.path(from)?;
            o.path(to)?;
            o.before(before);
        }
        Step::Swap { from, to, before, other, other_note } => {
            o.u8(4);
            o.path(from)?;
            o.path(to)?;
            o.before(before);
            o.before(other);
            o.str(other_note);
        }
        Step::Mode { to, exec, before } => {
            o.u8(5);
            o.path(to)?;
            o.u8((*exec).into());
            o.before(before);
        }
        Step::Restore { name, ino, hash, to } => {
            o.u8(6);
            o.str(name);
            o.u64(*ino);
            o.hash(*hash);
            o.path(to)?;
        }
        Step::MakeDir { to } => {
            o.u8(7);
            o.path(to)?;
        }
        Step::Trash { path, all } => {
            o.u8(8);
            o.path(path)?;
            o.u64(all.len() as u64);
            for (path, before) in all {
                o.path(path)?;
                o.before(before);
            }
        }
        Step::SetAside { path, before, name } => {
            o.u8(9);
            o.path(path)?;
            o.before(before);
            o.str(name);
        }
        Step::Junk { path, name } => {
            o.u8(10);
            o.path(path)?;
            o.str(name);
        }
    }
    Ok(o.0)
}

pub(crate) fn read_step(bytes: &[u8]) -> Result<Step> {
    let mut i = In(bytes);
    let step = match i.u8()? {
        1 => Step::Place { file: i.staged()?, to: i.path()? },
        2 => Step::Replace { file: i.staged()?, to: i.path()?, before: i.before()? },
        3 => Step::Move { from: i.path()?, to: i.path()?, before: i.before()? },
        4 => Step::Swap { from: i.path()?, to: i.path()?, before: i.before()?, other: i.before()?, other_note: i.string()? },
        5 => Step::Mode { to: i.path()?, exec: i.bool()?, before: i.before()? },
        6 => Step::Restore { name: i.string()?, ino: i.u64()?, hash: i.hash()?, to: i.path()? },
        7 => Step::MakeDir { to: i.path()? },
        8 => {
            let path = i.path()?;
            let n = i.u64()?;
            // 数は信じて先に取らない。足りなければ、読む途中でエラーになる
            let mut all = Vec::new();
            for _ in 0..n {
                all.push((i.path()?, i.before()?));
            }
            Step::Trash { path, all }
        }
        9 => Step::SetAside { path: i.path()?, before: i.before()?, name: i.string()? },
        10 => Step::Junk { path: i.path()?, name: i.string()? },
        _ => return Err(Error::Corrupt),
    };
    i.end()?;
    Ok(step)
}

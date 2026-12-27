//! 控えと戻しが読み書きするフォルダ。ネットワーク越しにつないだものかもしれないので、遅い、途中で切れる、書いたのに違う、を前提にする。
//!
//! フォルダを開いたままにせず、1回ごとに開いて閉じる。書いたら、そのつど書き切る。読む前には、手元に残っている写しを捨てて、
//! 本当に書かれているものを読む。

use std::fs::{DirBuilder, File, OpenOptions, hard_link, read_dir, remove_dir, remove_file, rename};
use std::io::{Error, ErrorKind, Result};
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{Advice, fadvise, statvfs};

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
        let file = File::open(self.at(path))?;
        let mut out = vec![0; size];
        let range = std::num::NonZeroU64::new(size as u64);
        // 頼めない置き場所もある。頼めなくても、読むことはできる
        let forget = || {
            let _ = fadvise(&file, at, range, Advice::DontNeed);
        };
        forget();
        file.read_exact_at(&mut out, at)?;
        forget();
        Ok(out)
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

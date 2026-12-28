//! ファイルの中身の置き場。1つのファイルを、フォルダの中の1つのファイルに置く。ここの関数は、別のスレッドで動かす

use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use crate::outside::hex;
use crate::protocol::PART_BYTES;
use crate::store::{private, private_dir, private_file};

/// 一度に読み書きする量
pub(crate) const CHUNK: usize = 256 * 1024;

type Shared = Arc<Mutex<File>>;
fn lock(file: &Shared) -> MutexGuard<'_, File> {
    file.lock().unwrap_or_else(PoisonError::into_inner)
}

/// ファイルの中身か、その一部。開いている間は、端末の置き場から捨てられても読める
#[derive(Clone)]
pub struct Body {
    file: Shared,
    from: u64,
    size: u64,
    at: u64,
}
impl Body {
    pub fn size(&self) -> u64 {
        self.size
    }
    pub(crate) fn slice(&self, from: u64, size: u64) -> Body {
        Body { file: self.file.clone(), from: self.from + from, size, at: 0 }
    }
    /// 中身のハッシュ
    pub(crate) fn hash(mut self) -> io::Result<String> {
        let mut hash = Sha256::new();
        let mut buf = vec![0; CHUNK.min(usize::try_from(self.size).unwrap_or(CHUNK))];
        let mut left = self.size;
        while left > 0 {
            let n = self.read(&mut buf)?;
            if n == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            hash.update(&buf[..n]);
            left -= n as u64;
        }
        Ok(hex(&hash.finalize()))
    }
}
impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = usize::try_from(self.size.saturating_sub(self.at)).unwrap_or(usize::MAX).min(buf.len());
        // 同じファイルを、何人かで読む。読む所は、それぞれが覚えている
        let mut file = lock(&self.file);
        file.seek(SeekFrom::Start(self.from + self.at))?;
        let n = file.read(&mut buf[..most])?;
        self.at += n as u64;
        Ok(n)
    }
}
impl Seek for Body {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.size.checked_add_signed(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
        };
        self.at = at.ok_or(ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

pub(crate) fn root(hashes: &[String]) -> String {
    hex(&Sha256::digest(hashes.concat()))
}
/// ファイルのハッシュ。4MB ごとの SHA-256（16進）をつなげた文字の SHA-256 で、ふつうの SHA-256 とは違う。[`crate::ItemFile`] の hash と比べられる
#[derive(Clone)]
pub struct FileHash {
    part: u64,
    size: u64,
    now: Sha256,
    done: Vec<String>,
}
impl Default for FileHash {
    fn default() -> FileHash {
        FileHash::with_part(PART_BYTES.unsigned_abs())
    }
}
impl FileHash {
    pub fn new() -> FileHash {
        FileHash::default()
    }
    pub(crate) fn with_part(part: u64) -> FileHash {
        FileHash { part, size: 0, now: Sha256::new(), done: Vec::new() }
    }
    pub fn update(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let left = self.part - self.size % self.part;
            let (now, rest) = bytes.split_at(usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len()));
            self.now.update(now);
            self.size += now.len() as u64;
            if self.size.is_multiple_of(self.part) {
                self.done.push(hex(&self.now.finalize_reset()));
            }
            bytes = rest;
        }
    }
    /// 大きさとハッシュ
    pub fn finish(self) -> (u64, String) {
        (self.size, self.root())
    }
    /// 終わりまで読む
    pub(crate) fn read(&mut self, from: &mut impl Read) -> io::Result<()> {
        let mut buf = vec![0; CHUNK];
        loop {
            match from.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => self.update(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
    pub(crate) fn size(&self) -> u64 {
        self.size
    }
    /// 部分ごとのハッシュ。最後は短くてもよい
    pub(crate) fn parts(&self) -> Vec<String> {
        let mut all = self.done.clone();
        if !self.size.is_multiple_of(self.part) {
            all.push(hex(&self.now.clone().finalize()));
        }
        all
    }
    pub(crate) fn root(&self) -> String {
        root(&self.parts())
    }
}
/// 全部を読んで、大きさとハッシュを返す。呼んだスレッドで計算する
pub fn file_hash(mut from: impl Read) -> io::Result<(u64, String)> {
    let mut hash = FileHash::new();
    hash.read(&mut from)?;
    Ok(hash.finish())
}

#[derive(Clone)]
pub(crate) struct Bodies {
    dir: Arc<Path>,
}
impl Bodies {
    pub fn new(dir: PathBuf) -> Bodies {
        Bodies { dir: dir.into() }
    }
    /// なければ、空で作る
    pub fn open(&self, name: &str) -> io::Result<Writing> {
        let file = private(&self.dir, name)?;
        let len = file.metadata()?.len();
        Ok(Writing { place: Some(self.clone()), file: Arc::new(Mutex::new(file)), len })
    }
    /// 同じディスクにあるファイルを、付け替えて置く
    pub fn take(&self, from: &Path, name: &str) -> io::Result<()> {
        private_dir(&self.dir)?;
        let to = self.dir.join(name);
        std::fs::rename(from, &to)?;
        private_file(&to)?;
        self.sync()
    }
    /// 置いたものを、元の場所に戻す。まだ付け替えていなければ、何もしない
    pub fn put_back(&self, name: &str, to: &Path) {
        // 戻せなければ、置き場の片づけで消える
        let _ = std::fs::rename(self.dir.join(name), to);
    }
    /// 名前も、ディスクへ書き切る。フォルダを開けない OS では、しなくてよい
    fn sync(&self) -> io::Result<()> {
        File::open(&self.dir).map_or(Ok(()), |dir| dir.sync_all())
    }
    /// 大きさがちょうど size のときだけ
    pub fn read(&self, name: &str, size: u64) -> Option<Body> {
        let file = File::open(self.dir.join(name)).ok()?;
        let there = file.metadata().ok()?.len();
        (there == size).then(|| Body { file: Arc::new(Mutex::new(file)), from: 0, size, at: 0 })
    }
    pub fn list(&self) -> io::Result<Vec<String>> {
        let all = match std::fs::read_dir(&self.dir) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            all => all?,
        };
        all.map(|e| Ok(e?.file_name().to_string_lossy().into_owned())).collect()
    }
    pub fn remove(&self, names: &[String]) -> io::Result<()> {
        for name in names {
            match std::fs::remove_file(self.dir.join(name)) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
    fn used(&self) -> io::Result<u64> {
        let mut sum = 0;
        for name in self.list()? {
            // 数えている間に消えることもある
            sum += std::fs::metadata(self.dir.join(name)).map_or(0, |m| m.len());
        }
        Ok(sum)
    }
}

/// 書いている途中のファイル
pub(crate) struct Writing {
    /// 端末に残すのをやめたら None。あとは、開いているこのファイルにだけある
    pub place: Option<Bodies>,
    file: Shared,
    pub len: u64,
}
impl Writing {
    /// 置き場の外の、使う側が指定したファイル
    pub fn outside(file: File) -> io::Result<Writing> {
        let len = file.metadata()?.len();
        Ok(Writing { place: None, file: Arc::new(Mutex::new(file)), len })
    }
    /// 終わりに足す。置き場が足りなければ、何も足さずに false
    pub fn push(&mut self, bytes: &[u8], limit: Option<u64>) -> io::Result<bool> {
        if let (Some(place), Some(limit)) = (&self.place, limit)
            && place.used()? + bytes.len() as u64 > limit
        {
            return Ok(false);
        }
        let mut file = lock(&self.file);
        file.seek(SeekFrom::Start(self.len))?;
        match file.write_all(bytes) {
            Ok(()) => self.len += bytes.len() as u64,
            Err(e) if matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded) => {
                file.set_len(self.len)?;
                return Ok(false);
            }
            Err(e) => return Err(e),
        }
        Ok(true)
    }
    pub fn cut(&mut self, len: u64) -> io::Result<()> {
        lock(&self.file).set_len(len)?;
        self.len = len;
        Ok(())
    }
    /// ディスクへ書き切る。新しく作ったファイルなら、名前も
    pub fn flush(&self, named: bool) -> io::Result<()> {
        lock(&self.file).sync_all()?;
        match &self.place {
            Some(place) if named => place.sync(),
            _ => Ok(()),
        }
    }
    pub fn body(&self) -> Body {
        Body { file: self.file.clone(), from: 0, size: self.len, at: 0 }
    }
}

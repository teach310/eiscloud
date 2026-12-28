//! ファイルの中身の置き場。1つのファイルを、フォルダの中の1つのファイルに置く。ここの関数は、別のスレッドで動かす

use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use crate::outside::hex;
use crate::store::private;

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
        // フォルダを開けない OS では、しなくてよい
        if named && let Some(dir) = self.place.as_ref().and_then(|p| File::open(&p.dir).ok()) {
            dir.sync_all()?;
        }
        Ok(())
    }
    pub fn body(&self) -> Body {
        Body { file: self.file.clone(), from: 0, size: self.len, at: 0 }
    }
}

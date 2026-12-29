//! ファイルの中身の置き場。1つのファイルを、フォルダの中の1つのファイルに置く。ここの関数は、別のスレッドで動かす

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::outside::hex;
use crate::protocol::PART_BYTES;
use crate::store::{private, private_dir, private_file, sync_dir, sync_parent};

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

/// 置き場の全部の大きさを、数え直すまで。ほかのプロセスが足したり捨てたりしたことに、これだけ遅れて気づく
const COUNTED: Duration = Duration::from_secs(1);

/// 名前は、置くたびに新しい乱数にする。どの記録からも指されなくなった名前は、二度と使わない。
/// だから、片づけるときに「使っていない」と分かったものを、あとから消してもよい
#[derive(Clone)]
pub(crate) struct Bodies {
    dir: Arc<Path>,
    /// 置き場のフォルダの名前を、ディスクへ書き切ったか
    named: Arc<AtomicBool>,
    /// 全部の大きさと、それを数えた時刻
    used: Arc<Mutex<Option<(Instant, u64)>>>,
}
impl Bodies {
    pub fn new(dir: PathBuf) -> Bodies {
        Bodies { dir: dir.into(), named: Arc::default(), used: Arc::default() }
    }
    /// 空で作り、書く役を持つ。もうだれかが持っていれば None
    pub fn create(&self, name: &str) -> io::Result<Option<Writing>> {
        let file = private(&self.dir, name)?;
        let alone = match file.try_lock() {
            Ok(()) => true,
            Err(TryLockError::WouldBlock) => return Ok(None),
            // ロックを使えない置き場でも、受け取れるようにする。続きからは、だれも書かない
            Err(TryLockError::Error(_)) => false,
        };
        Ok(Some(Writing { place: Some(self.clone()), file: Arc::new(Mutex::new(file)), len: 0, alone }))
    }
    /// 同じディスクにあるファイルを、付け替えて置く
    pub fn take(&self, from: &Path, name: &str) -> io::Result<()> {
        private_dir(&self.dir)?;
        let to = self.dir.join(name);
        std::fs::rename(from, &to)?;
        self.counted().take();
        private_file(&to)?;
        self.sync()
    }
    /// path が、置き場の中のファイルか
    pub fn holds(&self, path: &Path) -> bool {
        let real = |dir: &Path| std::fs::canonicalize(dir).ok();
        path.parent().and_then(real).is_some_and(|dir| Some(dir) == real(&self.dir))
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
    /// 前に途中で終わったものの、書く役を取る。ないか、まだだれかが書いているか、書く役を決められない置き場なら None
    pub fn resume(&self, name: &str) -> io::Result<Option<Writing>> {
        let file = match OpenOptions::new().read(true).write(true).open(self.dir.join(name)) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            file => file?,
        };
        if file.try_lock().is_err() {
            return Ok(None);
        }
        let len = file.metadata()?.len();
        Ok(Some(Writing { place: Some(self.clone()), file: Arc::new(Mutex::new(file)), len, alone: true }))
    }
    /// ないか、大きさが size と違えば None。開けないだけなら、ないことにせず、失敗を返す
    pub fn read(&self, name: &str, size: u64) -> io::Result<Option<Body>> {
        let file = match File::open(self.dir.join(name)) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            file => file?,
        };
        let there = file.metadata()?.len();
        Ok((there == size).then(|| Body { file: Arc::new(Mutex::new(file)), from: 0, size, at: 0 }))
    }
    /// 中身の名前を、ディスクへ書き切る。はじめは、置き場のフォルダの名前も
    fn sync(&self) -> io::Result<()> {
        sync_dir(&self.dir)?;
        if !self.named.load(Ordering::Relaxed) {
            // 書き切れなかったら、次もまた試す
            self.named.store(sync_parent(&self.dir)?, Ordering::Relaxed);
        }
        Ok(())
    }
    pub fn list(&self) -> io::Result<Vec<String>> {
        let all = match std::fs::read_dir(&self.dir) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            all => all?,
        };
        all.map(|e| Ok(e?.file_name().to_string_lossy().into_owned())).collect()
    }
    /// 消せた数と、消せなかった数。ほかの人が開いていると、消せない OS がある
    pub fn remove(&self, names: &[String]) -> (usize, usize) {
        self.counted().take();
        let left = |name: &&String| std::fs::remove_file(self.dir.join(name)).is_err_and(|e| e.kind() != ErrorKind::NotFound);
        let left = names.iter().filter(left).count();
        (names.len() - left, left)
    }
    fn counted(&self) -> MutexGuard<'_, Option<(Instant, u64)>> {
        self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn count(&self) -> io::Result<u64> {
        let mut sum = 0;
        for name in self.list()? {
            sum += match std::fs::metadata(self.dir.join(name)) {
                // 数えている間に消えることもある
                Err(e) if e.kind() == ErrorKind::NotFound => 0,
                there => there?.len(),
            };
        }
        Ok(sum)
    }
    /// 足しても limit に収まるか。足すたびに全部を数えると、数が多いほど遅くなるので、少しの間は覚えておく
    fn fits(&self, more: u64, limit: u64) -> io::Result<bool> {
        let mut known = self.counted();
        if let Some((at, sum)) = *known
            && at.elapsed() < COUNTED
            && sum + more <= limit
        {
            return Ok(true);
        }
        // 足りないと言う前には、必ず数え直す
        let sum = self.count()?;
        *known = Some((Instant::now(), sum));
        Ok(sum + more <= limit)
    }
    fn grew(&self, more: u64) {
        if let Some((_, sum)) = &mut *self.counted() {
            *sum += more;
        }
    }
}

/// 書いている途中のファイル。書く役は1人だけで、これがなくなるか、アプリが落ちると、空く
pub(crate) struct Writing {
    /// 端末に残すのをやめたら None。あとは、開いているこのファイルにだけある
    pub place: Option<Bodies>,
    file: Shared,
    pub len: u64,
    /// 書く役を、確かに持っている。持っていなければ、続きから書けるようには記録しない
    pub alone: bool,
}
impl Writing {
    /// 置き場の外の、使う側が指定したファイル
    pub fn outside(file: File) -> io::Result<Writing> {
        let len = file.metadata()?.len();
        Ok(Writing { place: None, file: Arc::new(Mutex::new(file)), len, alone: true })
    }
    /// 終わりに足す。置き場が足りなければ、何も足さずに false
    pub fn push(&mut self, bytes: &[u8], limit: Option<u64>) -> io::Result<bool> {
        if let (Some(place), Some(limit)) = (&self.place, limit)
            && !place.fits(bytes.len() as u64, limit)?
        {
            return Ok(false);
        }
        let mut file = lock(&self.file);
        file.seek(SeekFrom::Start(self.len))?;
        match file.write_all(bytes) {
            Ok(()) => {
                self.len += bytes.len() as u64;
                if let Some(place) = &self.place {
                    place.grew(bytes.len() as u64);
                }
            }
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
impl Drop for Writing {
    fn drop(&mut self) {
        // 中身を渡したあとも、受け取った人が開いたままにしている
        let _ = lock(&self.file).unlock();
    }
}

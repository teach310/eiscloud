//! ファイルの中身を置く、ディスクの上の場所。データベースは知らない。
//!
//! - `part/`  : 送りかけ。名前は乱数
//! - `whole/` : 全部届いて確認し終えたもの。名前は、まとまり、送った人、ID、大きさ、ハッシュから作る（files.rs の `whole_name`）
//!
//! `whole/` にあるものは変えない。名前を変えるだけで入れるので、途中までのものは入らない。
//! 時間のかかる仕事なので、データベースのスレッドからも、HTTP のスレッドからも呼ばない（起動のときの `list` を除く）。

use std::collections::HashMap;
use std::fs::{DirBuilder, File, OpenOptions, read_dir, remove_file, rename};
use std::io::{ErrorKind, Result};
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::crypto::hex;

/// 同じ部分を、いま誰が書いているか。あとから来たほうが引き継ぐ（前の接続は、切れたことにまだ気づいていないだけのことが多い）
#[derive(Default)]
struct Gate {
    turn: u64,
    /// 書き終えて、データベースに記録しようとしている。記録が済むまで、誰にも上書きさせない
    sealed: bool,
}

pub struct Disk {
    dir: PathBuf,
    gates: Mutex<HashMap<String, Arc<Mutex<Gate>>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()
}

/// ディスクにあるものの一覧。名前と大きさ
pub struct Listing {
    pub parts: HashMap<String, i64>,
    pub wholes: HashMap<String, i64>,
}

impl Disk {
    pub fn open(dir: &Path) -> Result<Disk> {
        for sub in ["part", "whole"] {
            DirBuilder::new().recursive(true).mode(0o700).create(dir.join(sub))?;
        }
        sync_dir(dir)?;
        Ok(Disk { dir: dir.into(), gates: Mutex::default() })
    }
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    fn path(&self, whole: bool, name: &str) -> PathBuf {
        self.dir.join(if whole { "whole" } else { "part" }).join(name)
    }
    pub fn list(&self) -> Result<Listing> {
        let read = |sub| -> Result<HashMap<String, i64>> {
            let mut out = HashMap::new();
            for entry in read_dir(self.dir.join(sub))? {
                let entry = entry?;
                let meta = entry.metadata()?;
                // このサーバーが作る名前だけを見る。ほかのものは、数えも消しもしない
                if let Some(name) = entry.file_name().to_str().filter(|n| meta.is_file() && is_name(n)) {
                    out.insert(name.into(), i64::try_from(meta.len()).unwrap_or(i64::MAX));
                }
            }
            Ok(out)
        };
        Ok(Listing { parts: read("part")?, wholes: read("whole")? })
    }

    /// 1つの部分を書く順番を取る。データベースで「まだ届いていない」ことを見る前に取る
    pub fn turn(self: &Arc<Disk>, key: String) -> Option<Turn> {
        // 一覧を持ったまま順番を取る。間が空くと、終わった順番の片づけと行き違い、2人が同時に書けてしまう
        let mut gates = lock(&self.gates);
        let gate = gates.entry(key.clone()).or_default().clone();
        let turn = {
            let mut g = lock(&gate);
            if g.sealed {
                return None;
            }
            g.turn += 1;
            g.turn
        };
        drop(gates);
        Some(Turn { disk: self.clone(), key, gate, turn })
    }

    /// 全部そろった送りかけを、確認し終えたものにする。途中で止まっても、もう一度呼べば続きから済む
    pub fn complete(&self, from: &str, to: &str, size: i64, now: i64) -> Result<bool> {
        let (part, whole) = (self.path(false, from), self.path(true, to));
        let fits = |f: &File| f.metadata().map(|m| i64::try_from(m.len()) == Ok(size));
        let file = match OpenOptions::new().write(true).open(&part) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // 前に、名前を変えたところまで済んでいた
                match File::open(&whole) {
                    Ok(done) if fits(&done)? => {
                        sync_dir(&self.dir.join("whole"))?;
                        return Ok(true);
                    }
                    // 空のファイルは、部分が1つもないので、ここで作る
                    _ if size == 0 => create(&part)?,
                    _ => return Ok(false),
                }
            }
            Err(e) => return Err(e),
        };
        if !fits(&file)? {
            return Ok(false);
        }
        file.set_modified(UNIX_EPOCH + Duration::from_millis(now.unsigned_abs()))?;
        file.sync_all()?;
        rename(&part, &whole)?;
        sync_dir(&self.dir.join("whole"))?;
        sync_dir(&self.dir.join("part"))?;
        Ok(true)
    }

    pub fn read(&self, name: &str) -> Result<File> {
        File::open(self.path(true, name))
    }
    /// 「最後に使われた時」を、ディスクの上にも残す。
    /// 控えから戻すと、データベースからは「最近使われた」ことも失われ、30日たつ前に消してしまうため
    pub fn touch(&self, name: &str, now: i64) -> Result<()> {
        match OpenOptions::new().write(true).open(self.path(true, name)) {
            Ok(file) => file.set_modified(UNIX_EPOCH + Duration::from_millis(now.unsigned_abs())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
    /// 使われていないと言われたものを消す。最後に使われたのが since より新しければ、消さずに、その時刻を返す
    pub fn expire(&self, whole: bool, name: &str, since: i64) -> Result<Option<i64>> {
        if whole && let Ok(meta) = std::fs::metadata(self.path(true, name)) {
            let used = meta.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
            let used = i64::try_from(used).unwrap_or(i64::MAX);
            if used > since {
                return Ok(Some(used));
            }
        }
        self.remove(whole, name).map(|()| None)
    }
    /// もうなければ、消えたことにする
    pub fn remove(&self, whole: bool, name: &str) -> Result<()> {
        match remove_file(self.path(whole, name)) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => sync_dir(&self.dir.join(if whole { "whole" } else { "part" })),
        }
    }
}

pub fn is_name(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn create(path: &Path) -> Result<File> {
    OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(path)
}

/// 1つの部分を書く順番
pub struct Turn {
    disk: Arc<Disk>,
    key: String,
    gate: Arc<Mutex<Gate>>,
    turn: u64,
}
impl Turn {
    /// name の offset から書き始める
    pub fn start(self, name: &str, offset: i64) -> Result<Writer> {
        let path = self.disk.path(false, name);
        let file = match OpenOptions::new().write(true).open(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let made = create(&path)?;
                sync_dir(&self.disk.dir.join("part"))?;
                made
            }
            opened => opened?,
        };
        Ok(Writer { turn: self, file, at: offset.unsigned_abs(), hash: Sha256::new() })
    }
}
impl Drop for Turn {
    fn drop(&mut self) {
        let mut gates = lock(&self.disk.gates);
        let mut g = lock(&self.gate);
        if g.turn == self.turn {
            g.sealed = false;
            // 途中でやめた書き込みが、あとから続かないようにする
            g.turn += 1;
            gates.remove(&self.key);
        }
    }
}

#[derive(Debug)]
pub enum Stopped {
    /// あとから来た同じ部分に譲った
    Taken,
    /// 中身が、端末の言うものと違う
    Differs,
    Disk(std::io::Error),
}
impl From<std::io::Error> for Stopped {
    fn from(e: std::io::Error) -> Stopped {
        Stopped::Disk(e)
    }
}

pub struct Writer {
    turn: Turn,
    file: File,
    at: u64,
    hash: Sha256,
}
impl Writer {
    pub fn write(&mut self, bytes: &[u8]) -> std::result::Result<(), Stopped> {
        self.hash.update(bytes);
        let g = lock(&self.turn.gate);
        if g.turn != self.turn.turn {
            return Err(Stopped::Taken);
        }
        // 順番を持っている間に書く。譲ったあとに、前の人の書き込みが重なることはない
        self.file.write_all_at(bytes, self.at)?;
        self.at += bytes.len() as u64;
        Ok(())
    }
    /// 中身を確認し、ディスクへ書き切る。返したものを捨てるまで、この部分は誰も上書きできない
    pub fn seal(self, hash: &str) -> std::result::Result<Turn, Stopped> {
        if hex(&self.hash.finalize()) != hash {
            return Err(Stopped::Differs);
        }
        {
            let mut g = lock(&self.turn.gate);
            if g.turn != self.turn.turn {
                return Err(Stopped::Taken);
            }
            g.sealed = true;
        }
        self.file.sync_data()?;
        Ok(self.turn)
    }
}

/// 読む側。1回に読む量は、呼ぶ側が決める
pub fn read_at(file: &File, at: i64, size: usize) -> Result<Vec<u8>> {
    let mut out = vec![0; size];
    file.read_exact_at(&mut out, at.unsigned_abs())?;
    Ok(out)
}

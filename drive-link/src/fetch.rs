//! 中身の受け取り。裏で動かし、見直しは待たない。
//!
//! 受け取り先の名前はファイルの ID で、毎回同じにする。途中で落ちても、通信の部品が続きから受け取れる。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use eiscloud_client::outside::Outside;
use eiscloud_client::protocol::is_file_id;
use eiscloud_client::{Code, FileRef, file_hash};
use eisdrive::state::Blob;
use eisdrive_store::Area;
use eisdrive_sync::Fetched;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::work::{Work, hex};

/// 同時に受け取る数
const MOST: usize = 2;
/// 受け取ったのに、だれも取りに来ないものを、開いたときに消すまで
const UNCLAIMED: Duration = Duration::from_secs(7 * 24 * 60 * 60);

enum Got {
    Running(JoinHandle<()>),
    /// [`Fetched::Ready`] を返せる。`release` されるまで消さない
    Ready,
    /// 次に頼まれたら、1回だけ失敗と答える
    Failed,
}

pub(crate) struct Fetches {
    dir: PathBuf,
    jobs: RefCell<HashMap<String, Got>>,
}

impl Fetches {
    /// このフォルダの外は消さない。途中のもの（`.eiscloud-`）は、通信の部品が片づける
    pub fn open(data: &Path, outside: &dyn Outside) -> io::Result<Fetches> {
        let dir = std::path::absolute(data)?.join("fetch");
        fs::create_dir_all(&dir)?;
        let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(outside.now()).unwrap_or_default());
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let ours = entry.file_name().to_str().is_some_and(is_file_id);
            let meta = entry.metadata()?;
            if ours && meta.is_file() && now.duration_since(meta.modified()?).is_ok_and(|age| age > UNCLAIMED) {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(Fetches { dir, jobs: RefCell::default() })
    }
}

impl Work {
    pub fn fetch(self: &Rc<Self>, area: Area, blob: Blob) -> io::Result<Fetched> {
        let group = self.group(area)?.to_owned();
        if !is_file_id(&blob.file) {
            return Ok(Fetched::Failed);
        }
        let to = self.fetches.dir.join(&blob.file);
        let mut jobs = self.fetches.jobs.borrow_mut();
        match jobs.get(&blob.file) {
            Some(Got::Running(task)) if !task.is_finished() => return Ok(Fetched::Busy),
            Some(Got::Ready) if to.is_file() => return Ok(Fetched::Ready(to)),
            // 途中で止まった受け取りも、失敗と同じ
            Some(Got::Running(_) | Got::Failed) => {
                jobs.remove(&blob.file);
                return Ok(Fetched::Failed);
            }
            Some(Got::Ready) | None => {}
        }
        let running = jobs.values().filter(|got| matches!(got, Got::Running(task) if !task.is_finished())).count();
        if running < MOST {
            let (work, name) = (self.clone(), blob.file.clone());
            let task = tokio::task::spawn_local(async move {
                let got = work.receive(&group, &blob, &to).await;
                let mut jobs = work.fetches.jobs.borrow_mut();
                match got {
                    Ok(true) => drop(jobs.insert(blob.file, Got::Ready)),
                    // ほかで受け取っている途中。次に頼まれたら、また始める
                    Ok(false) => drop(jobs.remove(&blob.file)),
                    Err(_) => drop(jobs.insert(blob.file, Got::Failed)),
                }
                drop(jobs);
                work.signal();
            });
            jobs.insert(name, Got::Running(task));
        }
        Ok(Fetched::Busy)
    }

    async fn receive(&self, group: &str, blob: &Blob, to: &Path) -> Result<bool, Code> {
        let size = i64::try_from(blob.size).map_err(|_| Code::Invalid)?;
        let from = FileRef { id: blob.file.clone(), size, hash: hex(&blob.hash), missing: false };
        for again in [false, true] {
            match self.cloud.save_file(group, &blob.file, Some(&from), to, None).await {
                Ok(_) => return Ok(true),
                Err(e) if e.0 == Code::Busy => return Ok(false),
                // 名前を付けたあとに落ちると、そろったファイルが残る。合っていれば使い、違えば取り直す
                Err(e) if e.0 == Code::Invalid && !again && to.symlink_metadata().is_ok() => {
                    if self.matches(to, size.unsigned_abs(), from.hash.clone()).await? {
                        return Ok(true);
                    }
                    fs::remove_file(to).map_err(|_| Code::Local)?;
                }
                Err(e) => return Err(e.0),
            }
        }
        Err(Code::Local)
    }

    async fn matches(&self, path: &Path, size: u64, hash: String) -> Result<bool, Code> {
        let path = path.to_owned();
        let (tell, wait) = oneshot::channel();
        self.outside
            .offload(Box::new(move || {
                let got = File::open(path).and_then(file_hash);
                let _ = tell.send(got.is_ok_and(|got| got == (size, hash)));
            }))
            .await;
        wait.await.map_err(|_| Code::Local)
    }

    pub fn release(&self, path: &Path) -> io::Result<()> {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return Ok(()) };
        if path.parent() != Some(&self.fetches.dir) || !is_file_id(name) {
            return Ok(());
        }
        self.fetches.jobs.borrow_mut().remove(name);
        match fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

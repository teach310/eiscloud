//! eisdrive の見直し（`drive-sync/`）の口 [`Remote`] を、端末の通信の部品（`client/`）の上に作る。決まりは docs/eisdrive.md にある。
//!
//! 通信の部品はほかのスレッドに渡せないので、通信用のスレッドを1つ持つ。[`Link`] は、そこへ頼んで返事を待つ。
//! 返事を待つのは、手元の記録とディスクの作業だけで、サーバーとの通信は、どの口でも待たない。

#![forbid(unsafe_code)]

mod fetch;
mod held;
mod work;

use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

pub use eiscloud_client::outside::{Net, Outside};
pub use eiscloud_client::{Code, Outcome};
use eisdrive::Hash;
use eisdrive::state::{Blob, Server};
pub use eisdrive_store::Area;
pub use eisdrive_sync::{Fetched, Remote};
use tokio::sync::mpsc;

use work::{Job, Work};

pub struct Config {
    /// 通信の部品の記録と、受け取りの一時ファイルを置くフォルダ。端末の登録は、ここに済ませておく
    pub data: PathBuf,
    /// 使うまとまりの ID
    pub groups: Vec<(Area, String)>,
    /// 同期する間隔（ミリ秒）。書いたときと [`Link::wake`] では、待たずに同期する
    pub every: u64,
}

/// 通信と、時計などの本物。通信用のスレッドの中で作る
pub type Connect = Box<dyn FnOnce() -> io::Result<(Rc<dyn Net>, Rc<dyn Outside>)> + Send>;

/// 送れなかった分。中身や名前は入れない
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Stuck {
    pub area: Area,
    pub id: String,
    pub reason: Code,
    /// 中身がこの記録にしかないかもしれないので、自動では捨てない。そのままでは、この件はそろわない
    pub kept: bool,
}

pub struct Link {
    /// 捨てると、通信用のスレッドが終わる
    jobs: Option<mpsc::UnboundedSender<Job>>,
    changes: Receiver<()>,
    changed: SyncSender<()>,
    thread: Option<JoinHandle<()>>,
}

fn stopped() -> io::Error {
    io::Error::other("link stopped")
}

/// 通信用のスレッドが終わったことを知らせる。合図がたまっていれば、それで足りる
struct Bell(SyncSender<()>);

impl Drop for Bell {
    fn drop(&mut self) {
        let _ = self.0.try_send(());
    }
}

impl Link {
    pub fn open(config: Config, connect: Connect) -> io::Result<Link> {
        let (jobs, queue) = mpsc::unbounded_channel();
        let (changed, changes) = sync_channel(1);
        let (opened, open) = std::sync::mpsc::sync_channel(1);
        let waker = changed.clone();
        let bell = Bell(changed.clone());
        let thread = std::thread::Builder::new().name("link".into()).spawn(move || {
            // 先に宣言して、最後に捨てる。頼みごとの受け口が閉じたあとに鳴る
            let _bell = bell;
            work::run(config, connect, queue, changed, opened)
        })?;
        open.recv().map_err(|_| stopped())??;
        Ok(Link { jobs: Some(jobs), changes, changed: waker, thread: Some(thread) })
    }

    /// 同期で何かが届いた、受け取りが終わった、などの合図。続けて起きた分は1つにまとまる。
    /// 通信用のスレッドが終わるとき（panic でも）は、必ず1回鳴る。止まったかは、ほかの口がエラーになることで分かる
    pub fn changes(&self) -> &Receiver<()> {
        &self.changes
    }

    /// [`Link::changes`] を、ほかからも鳴らすための送り口の写し。これを持っていても、通信用のスレッドが終われば、合図は鳴る
    pub fn waker(&self) -> SyncSender<()> {
        self.changed.clone()
    }

    /// いちばん新しい同期の結果。1回も終わっていなければ None。変わると合図が鳴る
    pub fn outcome(&self) -> io::Result<Option<Outcome>> {
        self.ask(|work| async move { Ok(work.outcome.get()) })
    }

    /// 次の間隔を待たずに同期する。つながったときに呼ぶ
    pub fn wake(&self) -> io::Result<()> {
        self.ask(|work| async move {
            work.wake.notify_one();
            Ok(())
        })
    }

    /// まだ送れていない変更の数
    pub fn pending(&self) -> io::Result<i64> {
        self.ask(|work| async move { work.pending() })
    }

    /// 送れていないものと、その理由
    pub fn held(&self) -> io::Result<Vec<Stuck>> {
        self.ask(|work| async move { work.stuck() })
    }

    /// サーバーに置く場所がなくて、まだ送れていないファイルがあるか
    pub fn full(&self) -> io::Result<bool> {
        self.ask(|work| async move { work.full() })
    }

    /// 通信の部品の記録がためた控えを捨てる
    pub fn release_memory(&self) -> io::Result<()> {
        self.ask(|work| async move {
            work.cloud.release_memory();
            Ok(())
        })
    }

    fn ask<T: Send + 'static, F: Future<Output = io::Result<T>> + 'static>(
        &self,
        work: impl FnOnce(Rc<Work>) -> F + Send + 'static,
    ) -> io::Result<T> {
        // tokio の受け口は、非同期の中から待つと panic するので、使わない
        let (tell, wait) = sync_channel(1);
        let job: Job = Box::new(move |state| {
            Box::pin(async move {
                let _ = tell.send(work(state).await);
            })
        });
        self.jobs.as_ref().ok_or_else(stopped)?.send(job).map_err(|_| stopped())?;
        wait.recv().map_err(|_| stopped())?
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Remote for Link {
    fn state(&mut self, area: Area) -> io::Result<Option<Server>> {
        self.ask(move |work| async move { work.state(area) })
    }
    fn version(&mut self, area: Area, id: &str) -> io::Result<Option<String>> {
        let id = id.to_owned();
        self.ask(move |work| async move { work.version(area, &id) })
    }
    fn spool(&mut self, area: Area) -> io::Result<PathBuf> {
        self.ask(move |work| async move { work.spool(area).await })
    }
    fn upload(&mut self, area: Area, copy: &Path, hash: Hash, size: u64) -> io::Result<String> {
        let copy = copy.to_owned();
        self.ask(move |work| async move { work.upload(area, &copy, hash, size).await })
    }
    fn put(&mut self, area: Area, id: &str, data: &str, file: Option<&str>, ver: Option<&str>) -> io::Result<bool> {
        let (id, data) = (id.to_owned(), data.to_owned());
        let (file, ver) = (file.map(str::to_owned), ver.map(str::to_owned));
        self.ask(move |work| async move { work.put(area, &id, &data, file, ver.as_deref()).await })
    }
    fn delete(&mut self, area: Area, id: &str, ver: &str, mark: &str) -> io::Result<bool> {
        let (id, ver, mark) = (id.to_owned(), ver.to_owned(), mark.to_owned());
        self.ask(move |work| async move { work.delete(area, &id, &ver, &mark).await })
    }
    fn fetch(&mut self, area: Area, _id: &str, blob: &Blob) -> io::Result<Fetched> {
        let blob = blob.clone();
        self.ask(move |work| async move { work.fetch(area, blob) })
    }
    fn release(&mut self, _area: Area, path: &Path) -> io::Result<()> {
        let path = path.to_owned();
        self.ask(move |work| async move { work.release(&path) })
    }
}

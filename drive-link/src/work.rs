//! 通信用のスレッドの中。[`Cloud`] を持つのは、ここだけ。
//!
//! 頼まれたことは1つずつする。1つの読み取りは待ちを挟まないので、その間に同期の返事が入って変わることはない。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::poll_fn;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::mpsc::SyncSender;
use std::task::Poll;

use eiscloud_client::outside::Outside;
use eiscloud_client::store::Store;
use eiscloud_client::{Cloud, Code, ItemView, Options, Outcome, Presence, Unknown, WriteError};
use eisdrive::Hash;
use eisdrive::state::{Blob, Server, There};
use eisdrive_store::Area;
use tokio::sync::{Notify, mpsc};
use tokio::task::{JoinHandle, LocalSet};

use crate::fetch::Fetches;
use crate::held::Waits;
use crate::{Config, Connect};

/// ファイルの ID ごとの、ハッシュと大きさ
type Known = HashMap<String, (Hash, u64)>;

fn slot(area: Area) -> usize {
    usize::from(area == Area::Family)
}

pub(crate) type Job = Box<dyn FnOnce(Rc<Work>) -> Pin<Box<dyn Future<Output = ()>>> + Send>;

/// 送るものを足している間は、この間だけ静かになるまで待ってから送る。長くても [`GATHER_MOST_MS`]
const GATHER_QUIET_MS: u64 = 200;
const GATHER_MOST_MS: u64 = 2000;

/// どの件にも使わない ID。これが「ない」と言われれば、受け取りが終わっている
const PROBE: &str = "0";

pub(crate) struct Work {
    pub cloud: Cloud,
    pub outside: Rc<dyn Outside>,
    pub groups: Vec<(Area, String)>,
    /// 開いてから、同期が1回は最後まで終わった
    synced: Cell<bool>,
    pub outcome: Cell<Option<Outcome>>,
    changed: SyncSender<()>,
    pub wake: Notify,
    send: Notify,
    spool: RefCell<Option<PathBuf>>,
    /// まだ送っていない件が使うファイルの、ハッシュと大きさ。同じ中身を使い回した件は、元の件が変わると、
    /// 通信の部品では分からなくなる。まとまりごとに分ける（[`slot`]）
    files: RefCell<[Known; 2]>,
    pub fetches: Fetches,
    pub waits: Waits,
}

/// 理由の名前だけを持つ。中身や ID は入れない
pub(crate) fn failed(code: Code) -> io::Error {
    let kind = if code == Code::DeviceFull { io::ErrorKind::StorageFull } else { io::ErrorKind::Other };
    io::Error::new(kind, code.as_str())
}

/// 先に終わったら、もう片方はやめる
async fn either(a: impl Future<Output = ()>, b: impl Future<Output = ()>) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    poll_fn(|cx| match a.as_mut().poll(cx) {
        Poll::Ready(()) => Poll::Ready(()),
        Poll::Pending => b.as_mut().poll(cx),
    })
    .await
}

pub(crate) fn run(
    config: Config,
    connect: Connect,
    mut queue: mpsc::UnboundedReceiver<Job>,
    changed: SyncSender<()>,
    opened: SyncSender<io::Result<()>>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(4).build() {
        Ok(runtime) => runtime,
        Err(e) => return drop(opened.send(Err(e))),
    };
    LocalSet::new().block_on(&runtime, async move {
        let every = config.every;
        let work = match open(config, connect, changed).await {
            Ok(work) => Rc::new(work),
            Err(e) => return drop(opened.send(Err(e))),
        };
        let _ = opened.send(Ok(()));
        let mut background = [
            tokio::task::spawn_local(work.clone().keep_synced(every)),
            tokio::task::spawn_local(work.clone().keep_sending()),
            tokio::task::spawn_local(work.clone().keep_discarding()),
        ];
        while let Some(job) = next(&mut queue, &mut background).await {
            job(work.clone()).await;
        }
    });
}

/// 次の頼まれごと。裏の仕事が1つでも止まったら、待っている途中でもやめる。
/// 古い姿を返し続けず、合図も切れる
async fn next(queue: &mut mpsc::UnboundedReceiver<Job>, background: &mut [JoinHandle<()>]) -> Option<Job> {
    poll_fn(|cx| {
        if background.iter_mut().any(|task| Pin::new(task).poll(cx).is_ready()) {
            return Poll::Ready(None);
        }
        queue.poll_recv(cx)
    })
    .await
}

async fn open(config: Config, connect: Connect, changed: SyncSender<()>) -> io::Result<Work> {
    let (net, outside) = connect()?;
    let store = Store::open(&config.data).map_err(|e| failed(e.0))?;
    let options = Options { keep_files: false, ..Options::default() };
    let cloud = Cloud::open(Rc::new(store), net, outside.clone(), options).await.map_err(|e| failed(e.0))?;
    let tell = changed.clone();
    // 入っている合図があれば、それで足りる
    cloud.on_change(move || {
        let _ = tell.try_send(());
    });
    let fetches = Fetches::open(&config.data, &*outside)?;
    Ok(Work {
        cloud,
        outside,
        groups: config.groups,
        synced: Cell::new(false),
        outcome: Cell::new(None),
        changed,
        wake: Notify::new(),
        send: Notify::new(),
        spool: RefCell::new(None),
        files: RefCell::default(),
        fetches,
        waits: Waits::default(),
    })
}

impl Work {
    pub fn signal(&self) {
        let _ = self.changed.try_send(());
    }

    async fn keep_synced(self: Rc<Self>, every: u64) {
        loop {
            let outcome = self.cloud.sync().await;
            let first = outcome == Outcome::Ok && !self.synced.replace(true);
            if self.outcome.replace(Some(outcome)) != Some(outcome) || first {
                self.signal();
            }
            if outcome == Outcome::Ok {
                self.send.notify_one();
            }
            either(self.outside.sleep(every), self.wake.notified()).await;
        }
    }

    /// 続けて足される間は、まとめて送り、まとめて同期する。1件ごとに同期すると、記録の確定が件数の何倍にもなる
    async fn keep_sending(self: Rc<Self>) {
        loop {
            self.send.notified().await;
            self.gather().await;
            let (sent, outcome) = self.cloud.send_queued().await;
            // 書いたときに同期しないので、つながらないことは、ここからも知らせる。戻ったことは、次の同期で分かる
            if matches!(outcome, Outcome::Offline | Outcome::Unregistered) && self.outcome.replace(Some(outcome)) != Some(outcome) {
                self.signal();
            }
            // 同期の返事で、送り直すものが増えることがある
            if sent {
                self.send.notify_one();
            }
        }
    }

    async fn gather(&self) {
        either(self.outside.sleep(GATHER_MOST_MS), async {
            let more = Cell::new(true);
            while more.replace(false) {
                either(self.outside.sleep(GATHER_QUIET_MS), async {
                    self.send.notified().await;
                    more.set(true);
                })
                .await;
            }
        })
        .await;
    }

    pub fn group(&self, area: Area) -> io::Result<&str> {
        let found = self.groups.iter().find(|(a, _)| *a == area);
        found.map(|(_, group)| group.as_str()).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no group"))
    }

    /// まとまりが見えていて、いまの姿が全部そろっている
    pub fn ready(&self, group: &str) -> io::Result<bool> {
        if !self.synced.get() {
            return Ok(false);
        }
        let probe = self.cloud.item(group, PROBE).map_err(|e| failed(e.0))?;
        Ok(matches!(probe, Presence::Unknown(Unknown::Missing)))
    }

    pub fn pending(&self) -> io::Result<i64> {
        self.cloud.pending_count().map_err(|e| failed(e.0))
    }

    pub fn full(&self) -> io::Result<bool> {
        self.cloud.any_full().map_err(|e| failed(e.0))
    }

    fn held_ids(&self, group: &str) -> io::Result<HashSet<String>> {
        let mut ids = HashSet::new();
        self.cloud
            .each_held(None, |h| {
                if h.group == group {
                    ids.insert(h.id);
                }
            })
            .map_err(|e| failed(e.0))?;
        Ok(ids)
    }

    pub fn state(&self, area: Area) -> io::Result<Option<Server>> {
        let group = self.group(area)?;
        if !self.ready(group)? {
            return Ok(None);
        }
        let mut server = Server::new();
        // ハッシュがまだ分からない件は、全部を読んでから決める
        let mut later = Vec::new();
        // まだ送っていない件が使うファイル。覚えたままにする
        let mut keep = HashSet::new();
        self.cloud
            .each_item(group, |item| {
                if item.pending {
                    keep.extend(item.files.iter().map(|f| f.id.clone()));
                }
                match self.blob(area, &item) {
                    Ok(blob) => {
                        let (id, there) = there(item, blob);
                        server.insert(id, there);
                    }
                    Err(()) => later.push(item),
                }
            })
            .map_err(|e| failed(e.0))?;
        for item in later {
            // 一覧を読んでいる間は、ほかの読み出しができないので、ここで引く
            if let [file] = item.files.as_slice() {
                self.recall(area, group, &file.id)?;
            }
            let (id, there) = match self.blob(area, &item) {
                Ok(blob) => there(item, blob),
                Err(()) => (item.id, There::Strange),
            };
            server.insert(id, there);
        }
        let whole = self
            .cloud
            .each_removed(group, |id, ver, was| drop(server.insert(id.into(), There::gone(ver, was))))
            .map_err(|e| failed(e.0))?;
        // 前の版が見えていると「戻された」と読まれ、本人の新しい中身が上書きされる
        for id in self.held_ids(group)? {
            server.insert(id, There::Strange);
        }
        // 途中までの一覧にないものは、送り終えたとは限らない
        if whole {
            let files = &mut self.files.borrow_mut()[slot(area)];
            files.retain(|id, _| keep.contains(id));
            if files.capacity() > files.len() * 4 + 64 {
                files.shrink_to_fit();
            }
        }
        // 1件ずつ順に足すと節が半分しか埋まらないので、まとめて作り直す
        Ok(whole.then(|| server.into_iter().collect()))
    }

    /// Err は、形が分からない
    fn blob(&self, area: Area, item: &ItemView) -> Result<Option<Blob>, ()> {
        let file = match item.files.as_slice() {
            [] => return Ok(None),
            [file] => file,
            _ => return Err(()),
        };
        let known = file.hash.as_deref().and_then(parse).zip(file.size.and_then(|s| u64::try_from(s).ok()));
        let (hash, size) = match known {
            Some(known) => {
                if item.pending {
                    self.remember(area, &file.id, known);
                }
                known
            }
            None => *self.files.borrow()[slot(area)].get(&file.id).ok_or(())?,
        };
        Ok(Some(Blob { file: file.id.clone(), hash, size }))
    }

    fn remember(&self, area: Area, file: &str, known: (Hash, u64)) {
        let files = &mut self.files.borrow_mut()[slot(area)];
        // 見直しのたびにほぼ同じなので、変わったときだけ ID を写す
        if files.get(file) != Some(&known) {
            files.insert(file.into(), known);
        }
    }

    /// 手元の記録にハッシュがあれば、覚える
    fn recall(&self, area: Area, group: &str, file: &str) -> io::Result<()> {
        let found = self.cloud.file_info(group, file).map_err(|e| failed(e.0))?;
        if let Some(known) = found.and_then(|(size, hash)| parse(&hash).zip(u64::try_from(size).ok())) {
            self.remember(area, file, known);
        }
        Ok(())
    }

    pub fn version(&self, area: Area, id: &str) -> io::Result<Option<String>> {
        let group = self.group(area)?;
        if !self.ready(group)? || self.held_ids(group)?.contains(id) {
            return Ok(None);
        }
        Ok(match self.cloud.item(group, id).map_err(|e| failed(e.0))? {
            Presence::Here(item) => Some(item.ver),
            _ => None,
        })
    }

    pub async fn put(&self, area: Area, id: &str, data: &str, file: Option<Blob>, ver: Option<&str>) -> io::Result<bool> {
        let group = self.group(area)?;
        if !self.ready(group)? || self.held_ids(group)?.contains(id) {
            return Ok(false);
        }
        let files: Vec<String> = file.iter().map(|b| b.file.clone()).collect();
        // まだ送っていないファイルを使う件は、送り終えるまで同期に載らないので、送る側に頼む。そちらが、送ったあとに同期する。
        // 名前の変更などは、大きいファイルを送っている間も待たせないように、すぐ同期する
        let mut unsent = false;
        for file in &files {
            unsent |= self.cloud.unsent_file(group, file).map_err(|e| failed(e.0))?;
        }
        let next = if unsent { &self.send } else { &self.wake };
        let wrote = self.cloud.write(|w| drop(w.put_if(group, id, data, &files, ver))).await;
        let done = self.wrote(wrote, next)?;
        // この件は、次に一覧を読むまでに、同じファイルの元の件がなくなっていることがある
        if let Some(b) = file.filter(|_| done) {
            self.remember(area, &b.file, (b.hash, b.size));
        }
        Ok(done)
    }

    pub async fn delete(&self, area: Area, id: &str, ver: &str, mark: &str) -> io::Result<bool> {
        let group = self.group(area)?;
        if !self.ready(group)? || self.held_ids(group)?.contains(id) {
            return Ok(false);
        }
        let wrote = self.cloud.write(|w| w.remove_if_as(group, id, ver, mark)).await;
        self.wrote(wrote, &self.wake)
    }

    fn wrote(&self, wrote: Result<(), WriteError>, next: &Notify) -> io::Result<bool> {
        match wrote {
            Ok(()) => {
                next.notify_one();
                Ok(true)
            }
            Err(e) if matches!(e.code, Code::Changed | Code::NotFound) => Ok(false),
            Err(e) => Err(failed(e.code)),
        }
    }

    pub async fn spool(&self, area: Area) -> io::Result<PathBuf> {
        self.group(area)?;
        let dir = self.spool.borrow().clone();
        let dir = match dir {
            Some(dir) => dir,
            None => {
                let dir = self.cloud.staging().await.map_err(|e| failed(e.0))?;
                self.spool.borrow_mut().insert(dir).clone()
            }
        };
        let mut name = [0; 16];
        self.outside.random(&mut name);
        Ok(dir.join(hex(&name)))
    }

    pub async fn upload(&self, area: Area, copy: &Path, hash: Hash, size: u64) -> io::Result<String> {
        let group = self.group(area)?;
        let added = match self.cloud.add_placed(group, copy).await {
            Ok(added) => added,
            Err(e) => {
                // 戻せずに別の場所に残った写し。元は本人のフォルダにあるので、消してよい
                if let Some(left) = e.left {
                    let _ = std::fs::remove_file(left);
                }
                return Err(failed(e.code));
            }
        };
        // 違っていた写しは、どの件も使わなければ、通信の部品が片づける
        if added.hash != hex(&hash) || added.size != size {
            return Err(failed(Code::Changed));
        }
        Ok(added.id)
    }
}

fn there(item: ItemView, blob: Option<Blob>) -> (String, There) {
    let missing = item.files.iter().any(|f| f.missing);
    (item.id, There::live(&item.data, blob, missing, item.ver, item.pending))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn parse(hash: &str) -> Option<Hash> {
    let mut out = Hash::default();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hash.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

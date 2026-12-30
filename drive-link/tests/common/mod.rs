//! 本物のサーバーを同じプロセスで動かし、通信と時計だけを、途中で曲げられる形にする
#![allow(dead_code)]

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eiscloud::accounts::{add_person, issue_code};
use eiscloud::db::Db;
use eiscloud::db::Real;
use eiscloud::files::Files;
use eiscloud_client::bodies::Body;
use eiscloud_client::http::{Http, System};
use eiscloud_client::outside::{Incoming, Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted};
use eiscloud_client::protocol::Scope;
use eiscloud_client::store::Store;
use eiscloud_client::{Cloud, Options};
use eisdrive_link::{Area, Config, Link, Remote};
use tokio::sync::oneshot;

/// どの端末の通信も曲げられる。試験の途中で切り替える
#[derive(Default)]
pub struct Switches {
    pub offline: AtomicBool,
    /// 同期の返事を「まだ続きがある」にする
    pub more: AtomicBool,
    /// 件を書く変更を、サーバーに断らせる
    pub poison: AtomicBool,
    /// これだけ受け取ったら、そのあとは何も届かない（0 なら曲げない）
    pub hang_after: AtomicU64,
    /// これだけ受け取ったら、切れる（0 なら曲げない）
    pub cut_after: AtomicU64,
    /// 届く中身を壊す
    pub corrupt: AtomicBool,
    pub panic: AtomicBool,
    /// 時計を進める量
    pub later: AtomicI64,
    /// 受け取りを始めた位置
    pub received: Mutex<Vec<u64>>,
    pub syncs: AtomicUsize,
}

struct Bent {
    inner: Http,
    switches: Arc<Switches>,
}

struct Stream {
    inner: Box<dyn Incoming>,
    switches: Arc<Switches>,
    got: u64,
}
impl Incoming for Stream {
    fn next(&mut self) -> Later<'_, Result<Option<Vec<u8>>, Offline>> {
        Box::pin(async move {
            let hang = self.switches.hang_after.load(Ordering::SeqCst);
            if hang != 0 && self.got >= hang {
                std::future::pending::<()>().await;
            }
            let cut = self.switches.cut_after.load(Ordering::SeqCst);
            if cut != 0 && self.got >= cut {
                return Err(Offline);
            }
            let mut next = self.inner.next().await?;
            if let Some(bytes) = &mut next {
                self.got += bytes.len() as u64;
                if self.switches.corrupt.load(Ordering::SeqCst) {
                    bytes.iter_mut().take(1).for_each(|b| *b ^= 1);
                }
            }
            Ok(next)
        })
    }
}

impl Net for Bent {
    fn call<'a>(&'a self, path: &'a str, key: Option<&'a str>, mut body: String) -> Later<'a, Result<Reply, Offline>> {
        Box::pin(async move {
            assert!(!self.switches.panic.load(Ordering::SeqCst), "試験で止める");
            if self.switches.offline.load(Ordering::SeqCst) {
                return Err(Offline);
            }
            let sync = path == "/v1/sync";
            if sync && self.switches.poison.load(Ordering::SeqCst) {
                body = body.replace(r#""kind":"put""#, r#""kind":"putx""#);
            }
            let mut reply = self.inner.call(path, key, body).await?;
            if sync {
                self.switches.syncs.fetch_add(1, Ordering::SeqCst);
                if self.switches.more.load(Ordering::SeqCst) {
                    // 続きを頼み続けるので、少し待つ
                    System.sleep(20).await;
                    reply.body = reply.body.replace(r#""more":false"#, r#""more":true"#);
                }
            }
            Ok(reply)
        })
    }
    fn send<'a>(&'a self, key: &'a str, part: PartInfo<'a>, body: Body, sent: &'a dyn Fn(u64)) -> Later<'a, Result<Reply, Offline>> {
        Box::pin(async move {
            if self.switches.offline.load(Ordering::SeqCst) {
                return Err(Offline);
            }
            self.inner.send(key, part, body, sent).await
        })
    }
    fn receive<'a>(&'a self, key: &'a str, file: Wanted<'a>, from: u64) -> Later<'a, Result<Received, Offline>> {
        Box::pin(async move {
            if self.switches.offline.load(Ordering::SeqCst) {
                return Err(Offline);
            }
            self.switches.received.lock().unwrap().push(from);
            let mut got = self.inner.receive(key, file, from).await?;
            got.body = got.body.map(|inner| Box::new(Stream { inner, switches: self.switches.clone(), got: 0 }) as Box<dyn Incoming>);
            Ok(got)
        })
    }
}

struct Clock {
    switches: Arc<Switches>,
}
impl Outside for Clock {
    fn now(&self) -> i64 {
        System.now() + self.switches.later.load(Ordering::SeqCst)
    }
    fn random(&self, out: &mut [u8]) {
        System.random(out);
    }
    fn sleep(&self, ms: u64) -> Later<'_, ()> {
        Box::pin(async move { System.sleep(ms).await })
    }
    fn offload(&self, work: Box<dyn FnOnce() + Send>) -> Later<'_, ()> {
        Box::pin(async move { System.offload(work).await })
    }
}

pub struct Temp(pub PathBuf);
impl Temp {
    pub fn new() -> Temp {
        let mut name = [0; 8];
        eiscloud_client::outside::entropy(&mut name);
        let name: String = name.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("eisdrive-link-{name}"));
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Site {
    pub dir: Temp,
    url: String,
    stop: Option<oneshot::Sender<()>>,
    server: Option<std::thread::JoinHandle<()>>,
    db: String,
    person: String,
    group: RefCell<Option<String>>,
    devices: AtomicUsize,
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

impl Site {
    pub fn new() -> Site {
        let dir = Temp::new();
        let db = dir.path().join("server.db").to_str().unwrap().to_owned();
        let person = {
            let db = Db::open(&db).unwrap();
            add_person(&db, &Real, "one", true, None).unwrap().unwrap()
        };
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (stop, stopped) = oneshot::channel::<()>();
        let files = Files::new(dir.path().join("files"), 1 << 40, 0);
        let path = db.clone();
        let server = std::thread::spawn(move || {
            let stopped = async move {
                let _ = stopped.await;
            };
            runtime().block_on(eiscloud::http::run(path, files, "127.0.0.1", port, stopped)).unwrap();
        });
        wait(|| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
        let url = format!("http://127.0.0.1:{port}");
        Site { dir, url, stop: Some(stop), server: Some(server), db, person, group: RefCell::new(None), devices: AtomicUsize::new(0) }
    }

    /// 端末を登録して、記録のフォルダを返す。まとまりは、はじめの端末が作る
    pub fn register(&self) -> (PathBuf, String) {
        let n = self.devices.fetch_add(1, Ordering::SeqCst);
        let data = self.dir.path().join(format!("device{n}"));
        let code = issue_code(&Db::open(&self.db).unwrap(), &Real, &self.person).unwrap().unwrap().code;
        let local = tokio::task::LocalSet::new();
        local.block_on(&runtime(), async {
            let store = Rc::new(Store::open(&data).unwrap());
            let cloud = Cloud::open(store, Rc::new(Http::new(&self.url).unwrap()), Rc::new(System), Options::default()).await.unwrap();
            cloud.register(&code, "device").await.unwrap();
            cloud.sync().await;
            if self.group.borrow().is_none() {
                let group = cloud.write(|w| w.create_group("drive", Scope::Private)).await.unwrap();
                cloud.sync().await;
                *self.group.borrow_mut() = Some(group);
            }
        });
        (data, self.group.borrow().clone().unwrap())
    }

    pub fn link(&self, data: &Path, group: &str, switches: &Arc<Switches>) -> Link {
        self.link_every(data, group, switches, 100)
    }

    /// every は、定期の同期の間隔
    pub fn link_every(&self, data: &Path, group: &str, switches: &Arc<Switches>, every: u64) -> Link {
        self.link_groups(data, vec![(Area::Mine, group.to_owned())], switches, every)
    }

    /// 家族のまとまりを作る。`data` の端末を開く前に呼ぶ
    pub fn family(&self, data: &Path) -> String {
        let local = tokio::task::LocalSet::new();
        local.block_on(&runtime(), async {
            let store = Rc::new(Store::open(data).unwrap());
            let cloud = Cloud::open(store, Rc::new(Http::new(&self.url).unwrap()), Rc::new(System), Options::default()).await.unwrap();
            let group = cloud.write(|w| w.create_group("drive", Scope::Family)).await.unwrap();
            cloud.sync().await;
            group
        })
    }

    /// 通信を閉じた端末の記録から、ファイルの大きさとハッシュを引く
    pub fn file_info(&self, data: &Path, group: &str, file: &str) -> Option<(i64, String)> {
        let local = tokio::task::LocalSet::new();
        local.block_on(&runtime(), async {
            let store = Rc::new(Store::open(data).unwrap());
            let cloud = Cloud::open(store, Rc::new(Http::new(&self.url).unwrap()), Rc::new(System), Options::default()).await.unwrap();
            cloud.file_info(group, file).unwrap()
        })
    }

    pub fn link_groups(&self, data: &Path, groups: Vec<(Area, String)>, switches: &Arc<Switches>, every: u64) -> Link {
        let config = Config { data: data.to_owned(), groups, every };
        let (url, switches) = (self.url.clone(), switches.clone());
        Link::open(
            config,
            Box::new(move || {
                let inner = Http::new(&url).map_err(|_| std::io::Error::other("url"))?;
                let net: Rc<dyn Net> = Rc::new(Bent { inner, switches: switches.clone() });
                let outside: Rc<dyn Outside> = Rc::new(Clock { switches });
                Ok((net, outside))
            }),
        )
        .unwrap()
    }

    pub fn device(&self) -> Device {
        let (data, group) = self.register();
        let switches = Arc::new(Switches::default());
        let link = self.link(&data, &group, &switches);
        Device { link, data, group, switches }
    }
}
impl Drop for Site {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

pub struct Device {
    pub link: Link,
    pub data: PathBuf,
    pub group: String,
    pub switches: Arc<Switches>,
}

pub fn wait(mut until: impl FnMut() -> bool) {
    let start = Instant::now();
    while !until() {
        assert!(start.elapsed() < Duration::from_secs(30), "待っても変わらない");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn ready(link: &mut Link) {
    wait(|| link.state(Area::Mine).unwrap().is_some());
}

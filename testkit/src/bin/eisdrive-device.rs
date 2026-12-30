//! 本物の通信でフォルダをそろえる端末。標準入力の1行を1つの頼みごととして順にして、1行ずつ答える。
//! test/drive-link.test.ts が、本物のサーバーにつなぎ、強制終了する。ゴミ箱はフォルダで代わりにし、質問には答えない
//!
//!     eisdrive-device <フォルダ> <サーバー>
//!
//! <フォルダ> の中の `folder/` をそろえる。通信の記録は `cloud/`、見直しの記録は `state/`、ゴミ箱は `bin/`

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{self, BufRead as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use eiscloud_client::bodies::Body;
use eiscloud_client::http::{Http, System};
use eiscloud_client::outside::{Incoming, Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted, clock, entropy};
use eiscloud_client::protocol::Scope;
use eiscloud_client::store::Store as Records;
use eiscloud_client::{Cloud, Options};
use eisdrive::Hash;
use eisdrive::gate::{Answer, Limits, Question};
use eisdrive::name::Os;
use eisdrive::plan::Settings;
use eisdrive::ports::{Ask, Bin};
use eisdrive::state::{Blob, Server};
use eisdrive::tree::Place;
use eisdrive_disk::local::LocalDisk;
use eisdrive_link::{Area, Config, Fetched, Link, Remote};
use eisdrive_store::Store;
use eisdrive_sync::Engine;
use tokio::task::LocalSet;

/// どこで強制終了するか
const SEND: u8 = 1;
const RECEIVE: u8 = 2;
const PUT: u8 = 3;

type Die = Arc<AtomicU8>;

fn die_at(die: &Die, at: u8) {
    if die.load(Ordering::SeqCst) == at {
        std::process::abort();
    }
}

struct Dying {
    inner: Http,
    die: Die,
}

struct Stream {
    inner: Box<dyn Incoming>,
    die: Die,
    got: Rc<AtomicU64>,
}
impl Incoming for Stream {
    fn next(&mut self) -> Later<'_, Result<Option<Vec<u8>>, Offline>> {
        Box::pin(async move {
            // 1つ目の部分を超えて受け取ったところ
            if self.got.load(Ordering::SeqCst) > 5 << 20 {
                die_at(&self.die, RECEIVE);
            }
            let next = self.inner.next().await?;
            if let Some(bytes) = &next {
                self.got.fetch_add(bytes.len() as u64, Ordering::SeqCst);
            }
            Ok(next)
        })
    }
}

impl Net for Dying {
    fn call<'a>(&'a self, path: &'a str, key: Option<&'a str>, body: String) -> Later<'a, Result<Reply, Offline>> {
        self.inner.call(path, key, body)
    }
    fn send<'a>(&'a self, key: &'a str, part: PartInfo<'a>, body: Body, sent: &'a dyn Fn(u64)) -> Later<'a, Result<Reply, Offline>> {
        // 1つ目の部分は送り終えている
        if part.part > 0 {
            die_at(&self.die, SEND);
        }
        self.inner.send(key, part, body, sent)
    }
    fn receive<'a>(&'a self, key: &'a str, file: Wanted<'a>, from: u64) -> Later<'a, Result<Received, Offline>> {
        Box::pin(async move {
            let mut got = self.inner.receive(key, file, from).await?;
            let die = self.die.clone();
            got.body = got.body.map(|inner| Box::new(Stream { inner, die, got: Rc::default() }) as Box<dyn Incoming>);
            Ok(got)
        })
    }
}

/// 見直しに渡したあとも、ここから同じ [`Link`] を見られるようにする
struct Shared {
    link: Rc<RefCell<Link>>,
    die: Die,
}
impl Remote for Shared {
    fn state(&mut self, area: Area) -> io::Result<Option<Server>> {
        self.link.borrow_mut().state(area)
    }
    fn version(&mut self, area: Area, id: &str) -> io::Result<Option<String>> {
        self.link.borrow_mut().version(area, id)
    }
    fn spool(&mut self, area: Area) -> io::Result<PathBuf> {
        self.link.borrow_mut().spool(area)
    }
    fn upload(&mut self, area: Area, copy: &Path, hash: Hash, size: u64) -> io::Result<String> {
        self.link.borrow_mut().upload(area, copy, hash, size)
    }
    fn put(&mut self, area: Area, id: &str, data: &str, file: Option<&Blob>, ver: Option<&str>) -> io::Result<bool> {
        let done = self.link.borrow_mut().put(area, id, data, file, ver)?;
        // ファイルの件だけ。空のフォルダだけで終わると、何も試せない
        if done && file.is_some() {
            die_at(&self.die, PUT);
        }
        Ok(done)
    }
    fn delete(&mut self, area: Area, id: &str, ver: &str, mark: &str) -> io::Result<bool> {
        self.link.borrow_mut().delete(area, id, ver, mark)
    }
    fn fetch(&mut self, area: Area, id: &str, blob: &Blob) -> io::Result<Fetched> {
        self.link.borrow_mut().fetch(area, id, blob)
    }
    fn release(&mut self, area: Area, path: &Path) -> io::Result<()> {
        self.link.borrow_mut().release(area, path)
    }
}

struct Trash(PathBuf, Cell<u32>);
impl Bin for Trash {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        loop {
            self.1.set(self.1.get() + 1);
            let at = self.0.join(self.1.get().to_string());
            if !at.exists() {
                fs::rename(path, &at)?;
                return Ok(at);
            }
        }
    }
}

struct Nobody;
impl Ask for Nobody {
    fn show(&self, _: &[&Question]) {}
    fn answers(&self) -> Vec<(u64, Answer)> {
        Vec::new()
    }
}

struct Drive {
    link: Rc<RefCell<Link>>,
    engine: Engine<LocalDisk, Trash, Shared, Nobody>,
}

fn open(base: &Path, url: &str, group: String, die: &Die) -> Result<Drive, String> {
    let config = Config { data: base.join("cloud"), groups: vec![(Area::Mine, group)], every: 100 };
    let (url, dying) = (url.to_owned(), die.clone());
    let link = Link::open(
        config,
        Box::new(move || {
            let inner = Http::new(&url).map_err(|_| io::Error::other("url"))?;
            let net: Rc<dyn Net> = Rc::new(Dying { inner, die: dying });
            let outside: Rc<dyn Outside> = Rc::new(System);
            Ok((net, outside))
        }),
    )
    .map_err(|e| e.to_string())?;
    let link = Rc::new(RefCell::new(link));
    for dir in ["folder", "bin"] {
        fs::create_dir_all(base.join(dir)).map_err(|e| e.to_string())?;
    }
    let store = Store::open(&base.join("state")).map_err(|e| e.to_string())?;
    let random = Box::new(|| {
        let mut bytes = [0; 16];
        entropy(&mut bytes);
        bytes
    });
    let shared = Shared { link: link.clone(), die: die.clone() };
    let mut engine = Engine::new(store, Trash(base.join("bin"), Cell::new(0)), shared, Nobody, random);
    let folder = base.join("folder").canonicalize().map_err(|e| e.to_string())?;
    let mut disk = LocalDisk::open(&folder).map_err(|e| e.to_string())?;
    // 書いてすぐ読めるようにする
    disk.quiet = 0;
    let place = Place { os: Os::Linux, root: folder.as_os_str().len(), path: 4000 };
    let settings = Settings { place, limits: Limits::default(), offset: 0, most: None, large: 20 << 20, large_wait: 600_000 };
    engine.add(Area::Mine, disk, settings);
    if !folder.join(".eisdrive/id").exists() {
        engine.adopt(Area::Mine).map_err(|e| e.to_string())?;
    }
    Ok(Drive { link, engine })
}

/// 登録して、まとまりの ID を返す。はじめの端末は、まとまりを作る
fn register(data: &Path, url: &str, code: &str) -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let net = Http::new(url).map_err(|e| format!("{e:?}"))?;
    LocalSet::new().block_on(&runtime, async {
        let store = Rc::new(Records::open(data).map_err(|e| e.to_string())?);
        let cloud = Cloud::open(store, Rc::new(net), Rc::new(System), Options::default()).await.map_err(|e| e.to_string())?;
        cloud.register(code, "device").await.map_err(|e| e.to_string())?;
        cloud.sync().await;
        let found = cloud.groups("drive").map_err(|e| e.to_string())?.into_iter().next();
        let group = match found {
            Some(found) => found.group,
            None => cloud.write(|w| w.create_group("drive", Scope::Private)).await.map_err(|e| e.code.as_str().to_owned())?,
        };
        cloud.sync().await;
        Ok(group)
    })
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(base), Some(url)) = (args.next(), args.next()) else { panic!("フォルダと、サーバー") };
    let base = PathBuf::from(base);
    let die = Die::default();
    let saved = fs::read_to_string(base.join("group")).ok();
    let mut drive = saved.map(|group| open(&base, &url, group, &die).expect("開く"));
    println!("ready");
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let words: Vec<&str> = line.split(' ').collect();
        let answer = match words[..] {
            ["register", code] => register(&base.join("cloud"), &url, code).and_then(|group| {
                fs::write(base.join("group"), &group).map_err(|e| e.to_string())?;
                drive = Some(open(&base, &url, group, &die)?);
                Ok("ok".into())
            }),
            ["die", at] => {
                let at = match at {
                    "send" => SEND,
                    "receive" => RECEIVE,
                    "put" => PUT,
                    _ => panic!("知らない場所"),
                };
                die.store(at, Ordering::SeqCst);
                Ok("ok".into())
            }
            // 見直しを1回。later は、時計を進める量
            ["look", later] => look(drive.as_mut().expect("登録"), clock() + later.parse::<i64>().expect("数")),
            _ => panic!("知らない頼みごと"),
        };
        println!("{}", answer.unwrap_or_else(|e| format!("error {e}")));
    }
}

/// したことの数、送れていない変更の数、断られた件の数
fn look(drive: &mut Drive, now: i64) -> Result<String, String> {
    let done = drive.engine.look(now).done;
    let link = drive.link.borrow();
    let pending = link.pending().map_err(|e| e.to_string())?;
    let held = link.held().map_err(|e| e.to_string())?.len();
    Ok(format!("{done} {pending} {held}"))
}

//! `random.rs` の土台。本物のサーバー、本物の `Link`・`Engine`・`LocalDisk`・`Store` を使い、
//! 通信（曲げるため）、時計（進めるため）、ゴミ箱、質問の画面だけを替える。
//!
//! 人は2人。1人目が端末2台（0 と 1）、2人目が1台（2）。どの端末も「自分だけ」と「家族」の2つのフォルダを持つ。
//!
//! 落ち方は2つ。見直しの中の呼び出し（`drive-sync` の試験と同じ数え方。ディスク、サーバーの口、ゴミ箱、記録に書く直前）と、
//! 通信。通信で落ちるときは、返事を待ったまま止まるので、そのあとのことは何も起きない。どちらも、`Engine`・`Link` を
//! 捨てて開き直す。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eiscloud::accounts::{add_person, issue_code};
use eiscloud::db::{Db, Real};
use eiscloud::files::Files;
use eiscloud_client::bodies::Body;
use eiscloud_client::http::{Http, System};
use eiscloud_client::outside::{Incoming, Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted};
use eiscloud_client::protocol::Scope;
use eiscloud_client::{Cloud, Options};
use eisdrive::Hash;
use eisdrive::gate::Limits;
use eisdrive::name::{Os, normal};
use eisdrive::plan::Settings;
use eisdrive::state::{Blob, Server as ServerView, There};
use eisdrive::tree::Place;
use eisdrive_disk::local::LocalDisk;
use eisdrive_link::{Area, Config, Fetched, Link, Remote};
use eisdrive_store::Store;
use eisdrive_sync::{Engine, Report};
use tokio::sync::oneshot;

use crate::sync::book::label;
use crate::sync::{Asker, Crash, Faulty, Rng, Screen, Shared, TestBin, step};

pub const AREAS: [Area; 2] = [Area::Mine, Area::Family];
/// 端末ごとの、人
pub const PEOPLE: [usize; 3] = [0, 0, 1];
/// 同期する間隔（ミリ秒）。待つ時間を短くするため
const EVERY: u64 = 5;

fn folder_name(area: Area) -> &'static str {
    match area {
        Area::Mine => "mine",
        Area::Family => "family",
    }
}

fn random_bytes() -> [u8; 16] {
    let mut bytes = [0; 16];
    eiscloud_client::outside::entropy(&mut bytes);
    bytes
}

/// 失敗したときに出す記録
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<String>>>);
impl Log {
    pub fn push(&self, line: String) {
        if std::env::var_os("LINK_TRACE").is_some() {
            eprintln!("{line}");
        }
        self.0.lock().unwrap().push(line);
    }
    pub fn text(&self) -> String {
        self.0.lock().unwrap().join("\n")
    }
}

// ---- 通信 ----

/// 1台の端末の通信の障害。通信用のスレッドと、試験のスレッドの両方が見る
#[derive(Default)]
pub struct Faults {
    name: usize,
    log: Log,
    pub offline: AtomicBool,
    /// でたらめな障害を混ぜる
    pub on: AtomicBool,
    rng: AtomicU64,
    pub calls: AtomicU64,
    /// この回の通信の、前（false）か、あと（true）で落ちる
    pub crash: Mutex<Option<(u64, bool)>>,
    pub dead: AtomicBool,
    pub syncs: AtomicUsize,
}

impl Faults {
    fn roll(&self, n: u64) -> u64 {
        Rng(self.rng.fetch_add(0x2545_f491_4f6c_dd1d, Ordering::SeqCst)).next() % n
    }
    fn say(&self, what: &str, path: &str) {
        self.log.push(format!("{}: 通信 {what} {path}", self.name));
    }
    /// 落ちていたら、返らない。返り値が true なら、呼んだあとで落ちる。
    /// `counted` は、変更かファイルを運ぶ呼び出し。落ちる回は、これだけで数える（何も運ばない同期が、大半を占めるため）
    async fn enter(&self, counted: bool) -> bool {
        if self.dead.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if !counted {
            return false;
        }
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let crash = *self.crash.lock().unwrap();
        match crash {
            Some((at, false)) if at <= n => {
                self.die("前").await;
                false
            }
            Some((at, true)) => at <= n,
            _ => false,
        }
    }
    async fn die(&self, when: &str) {
        self.say(when, "で落ちた");
        self.dead.store(true, Ordering::SeqCst);
        std::future::pending::<()>().await;
    }
}

struct Bent {
    inner: Http,
    faults: Arc<Faults>,
}

/// 受け取る途中で切れる。はじめの分を半分だけ渡して、そのあとは何も届かない
struct Cut {
    inner: Box<dyn Incoming>,
    done: bool,
}
impl Incoming for Cut {
    fn next(&mut self) -> Later<'_, Result<Option<Vec<u8>>, Offline>> {
        Box::pin(async move {
            if self.done {
                return Err(Offline);
            }
            self.done = true;
            let next = self.inner.next().await?;
            Ok(next.map(|mut bytes| {
                bytes.truncate(bytes.len() / 2);
                bytes
            }))
        })
    }
}

/// 中身が化けたまま、正常に最後まで届く。はじめの1バイトを変える
struct Flip {
    inner: Box<dyn Incoming>,
    done: bool,
}
impl Incoming for Flip {
    fn next(&mut self) -> Later<'_, Result<Option<Vec<u8>>, Offline>> {
        Box::pin(async move {
            let mut next = self.inner.next().await?;
            if let Some(byte) = next.as_mut().and_then(|bytes| bytes.first_mut())
                && !self.done
            {
                *byte ^= 1;
                self.done = true;
            }
            Ok(next)
        })
    }
}

/// 断らせる。`"kind":"put"` を知らない種類にすると Invalid、ファイルの ID を別のものにすると NoFile
fn refuse(faults: &Faults, body: String) -> String {
    let files = body.find(r#""files":[""#).map(|at| at + r#""files":[""#.len());
    let (what, new) = match files.filter(|_| faults.roll(2) == 0) {
        Some(at) => {
            let mut new = body.clone();
            let other = if new.as_bytes()[at] == b'Z' { "Y" } else { "Z" };
            new.replace_range(at..=at, other);
            ("NoFile", new)
        }
        None if body.contains(r#""kind":"delete""#) && faults.roll(2) == 0 => {
            ("Invalid（消す）", body.replace(r#""kind":"delete""#, r#""kind":"deletex""#))
        }
        None => ("Invalid（書く）", body.replace(r#""kind":"put""#, r#""kind":"putx""#)),
    };
    if new != body {
        faults.say(&format!("断る {what}"), "/v1/sync");
    }
    new
}

impl Net for Bent {
    fn call<'a>(&'a self, path: &'a str, key: Option<&'a str>, mut body: String) -> Later<'a, Result<Reply, Offline>> {
        Box::pin(async move {
            let ops = path == "/v1/sync" && body.contains(r#""kind":""#);
            let after = self.faults.enter(ops || path != "/v1/sync").await;
            if self.faults.offline.load(Ordering::SeqCst) {
                return Err(Offline);
            }
            let roll = if self.faults.on.load(Ordering::SeqCst) { self.faults.roll(100) } else { 100 };
            // 何も運ばない同期は、たくさんあるので、たまにだけ曲げる
            let roll = if path == "/v1/sync" && !ops && self.faults.roll(5) != 0 { 100 } else { roll };
            match roll {
                0..6 => {
                    self.faults.say("届かない", path);
                    return Err(Offline);
                }
                6..10 => System.sleep(10 + self.faults.roll(100)).await,
                24..40 if ops => body = refuse(&self.faults, body),
                _ => {}
            }
            let reply = self.inner.call(path, key, body).await;
            if after {
                self.faults.die("返事の前").await;
            }
            if (10..24).contains(&roll) {
                self.faults.say("返事を失う", path);
                return Err(Offline);
            }
            if path == "/v1/sync" && reply.is_ok() {
                self.faults.syncs.fetch_add(1, Ordering::SeqCst);
            }
            reply
        })
    }
    fn send<'a>(&'a self, key: &'a str, part: PartInfo<'a>, body: Body, sent: &'a dyn Fn(u64)) -> Later<'a, Result<Reply, Offline>> {
        Box::pin(async move {
            let after = self.faults.enter(true).await;
            if self.faults.offline.load(Ordering::SeqCst) {
                return Err(Offline);
            }
            let roll = if self.faults.on.load(Ordering::SeqCst) { self.faults.roll(100) } else { 100 };
            match roll {
                // 部分に分かれるファイルでは、2つ目からここに来ると、送る途中で切れたのと同じ
                0..10 => {
                    self.faults.say("届かない", "send");
                    return Err(Offline);
                }
                10..15 => System.sleep(10 + self.faults.roll(100)).await,
                _ => {}
            }
            let reply = self.inner.send(key, part, body, sent).await;
            if after {
                self.faults.die("返事の前").await;
            }
            if (15..30).contains(&roll) {
                self.faults.say("返事を失う", "send");
                return Err(Offline);
            }
            reply
        })
    }
    fn receive<'a>(&'a self, key: &'a str, file: Wanted<'a>, from: u64) -> Later<'a, Result<Received, Offline>> {
        Box::pin(async move {
            let after = self.faults.enter(true).await;
            if self.faults.offline.load(Ordering::SeqCst) {
                return Err(Offline);
            }
            let roll = if self.faults.on.load(Ordering::SeqCst) { self.faults.roll(100) } else { 100 };
            if roll < 10 {
                self.faults.say("届かない", "receive");
                return Err(Offline);
            }
            let mut got = self.inner.receive(key, file, from).await?;
            if after {
                self.faults.die("返事の前").await;
            }
            if (10..40).contains(&roll) {
                self.faults.say("途中で切れる", "receive");
                got.body = got.body.map(|inner| Box::new(Cut { inner, done: false }) as Box<dyn Incoming>);
            }
            if (40..55).contains(&roll) {
                self.faults.say("中身が化ける", "receive");
                got.body = got.body.map(|inner| Box::new(Flip { inner, done: false }) as Box<dyn Incoming>);
            }
            Ok(got)
        })
    }
}

struct Clock {
    later: Arc<AtomicI64>,
}
impl Outside for Clock {
    fn now(&self) -> i64 {
        System.now() + self.later.load(Ordering::SeqCst)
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

// ---- サーバー ----

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "待っても{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 本物のサーバー。止めて、同じデータで動かし直せる
pub struct Server {
    dir: PathBuf,
    db: String,
    port: u16,
    running: Option<(oneshot::Sender<()>, std::thread::JoinHandle<()>)>,
}

impl Server {
    fn new(dir: &Path) -> Server {
        let db = dir.join("server.db").to_str().unwrap().to_owned();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        Server { dir: dir.to_owned(), db, port, running: None }
    }
    pub fn start(&mut self) {
        let (stop, stopped) = oneshot::channel::<()>();
        let files = Files::new(self.dir.join("files"), 1 << 40, 0);
        let (path, port) = (self.db.clone(), self.port);
        let thread = std::thread::spawn(move || {
            let stopped = async move {
                let _ = stopped.await;
            };
            runtime().block_on(eiscloud::http::run(path, files, "127.0.0.1", port, stopped)).unwrap();
        });
        until("サーバーが動かない", || {
            assert!(!thread.is_finished(), "サーバーが止まった");
            std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
        self.running = Some((stop, thread));
    }
    pub fn stop(&mut self) {
        if let Some((stop, thread)) = self.running.take() {
            drop(stop);
            thread.join().unwrap();
        }
    }
    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    pub fn db(&self) -> Db {
        Db::open(&self.db).unwrap()
    }
    /// いまある件の (ID, 版, ファイルの中身)
    pub fn items(&self, group: &str) -> Vec<(String, String, Option<String>)> {
        let db = self.db();
        let sql = "SELECT i.id, i.ver, f.name, u.id FROM items i
             LEFT JOIN uses u ON u.group_id = i.group_id AND u.item = i.id AND u.ver = i.ver
             LEFT JOIN files f ON f.n = u.file
             WHERE i.group_id = ?1 AND i.data IS NOT NULL ORDER BY i.id";
        let mut statement = db.raw.prepare(sql).unwrap();
        let rows = statement
            .query_map([group], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))
            })
            .unwrap();
        rows.map(Result::unwrap)
            .map(|(id, ver, name, file)| {
                let body = file.map(|_| name.and_then(|n| self.body(&n)).unwrap_or_else(|| "（中身がない）".into()));
                (id, ver, body)
            })
            .collect()
    }
    fn body(&self, name: &str) -> Option<String> {
        let bytes = fs::read(self.dir.join("files/whole").join(name)).ok()?;
        Some(label(&String::from_utf8_lossy(&bytes)).to_string())
    }
    /// 前の版まで含めて、サーバーが預かっている中身
    pub fn kept(&self) -> Vec<String> {
        let db = self.db();
        let mut statement = db.raw.prepare("SELECT DISTINCT f.name FROM uses u JOIN files f ON f.n = u.file").unwrap();
        let rows = statement.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.filter_map(|name| self.body(&name.unwrap())).collect()
    }
    /// 「自分だけ」のまとまりを、持ち主でない人の端末に渡した数
    pub fn leaked(&self) -> i64 {
        let sql = "SELECT count(*) FROM seen s JOIN devices d ON d.id = s.device JOIN groups g ON g.id = s.group_id
             WHERE g.scope = 'private' AND g.owner <> d.person";
        self.db().raw.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.running.take() {
            drop(stop);
            let _ = thread.join();
        }
    }
}

// ---- 端末 ----

/// 見直しから通信の部品を呼ぶ口。呼ぶ回数を数えて、落ちる
pub struct Port {
    link: Rc<RefCell<Link>>,
    control: Shared,
    faults: Arc<Faults>,
    /// 開いたときまでに終わっていた同期の回数。増えていなければ、開いてから一度も同期していない
    syncs_before: usize,
    die_after_write: Rc<Cell<bool>>,
    sent: Sent,
}

/// 直後に落ちた書き込み（フォルダ、件の ID、中身）
type Sent = Rc<RefCell<Option<(Area, String, String)>>>;

macro_rules! forward {
    ($($name:ident($($arg:ident: $type:ty),*) -> $out:ty;)*) => {$(
        fn $name(&mut self, $($arg: $type),*) -> io::Result<$out> {
            step(&self.control, stringify!($name), None, false, || self.link.borrow_mut().$name($($arg),*))
        }
    )*};
}

impl Remote for Port {
    /// 渡す姿の決まりも、その場で確認する。破っても、最後の様子は同じになることがある
    fn state(&mut self, area: Area) -> io::Result<Option<ServerView>> {
        let held =
            |link: &Link| -> io::Result<Vec<String>> { Ok(link.held()?.into_iter().filter(|h| h.area == area).map(|h| h.id).collect()) };
        let before = held(&self.link.borrow())?;
        let got = step(&self.control, "state", None, false, || self.link.borrow_mut().state(area))?;
        if let Some(server) = &got {
            assert!(self.faults.syncs.load(Ordering::SeqCst) > self.syncs_before, "はじめの同期の前に、姿を返した");
            for id in held(&self.link.borrow())?.iter().filter(|id| before.contains(id)) {
                assert!(matches!(server.get(id.as_str()), Some(There::Strange)), "送れなかった分がある件が「分からない」でない");
            }
        }
        Ok(got)
    }
    /// ファイルを新しく送った直後（控えの行が、書く前に進んでいなければ困る所）で落ちる
    fn put(&mut self, area: Area, id: &str, data: &str, file: Option<&Blob>, ver: Option<&str>) -> io::Result<bool> {
        let got = step(&self.control, "put", None, false, || self.link.borrow_mut().put(area, id, data, file, ver));
        // 名前をずらす書き込みと答えは、控えを進めない。確認するのは、ファイルを新しく送る書き込み
        if ver.is_none() && file.is_some() && self.die_after_write.take() {
            *self.sent.borrow_mut() = Some((area, id.to_owned(), data.to_owned()));
            self.faults.log.push(format!("{}: 書いた直後に落ちる", self.faults.name));
            resume_unwind(Box::new(Crash));
        }
        got
    }
    /// 渡されたものは、その場で突き合わせる。フォルダに書く直前にも確認があるので、最後の様子だけでは気づけない
    fn fetch(&mut self, area: Area, id: &str, blob: &Blob) -> io::Result<Fetched> {
        let got = step(&self.control, "fetch", None, false, || self.link.borrow_mut().fetch(area, id, blob))?;
        if let Fetched::Ready(path) = &got {
            let (size, hash) = eiscloud_client::file_hash(fs::File::open(path)?)?;
            let want: String = blob.hash.iter().map(|b| format!("{b:02x}")).collect();
            assert!(size == blob.size && hash == want, "受け取った中身が違うのに、渡された");
        }
        Ok(got)
    }
    forward! {
        version(area: Area, id: &str) -> Option<String>;
        spool(area: Area) -> PathBuf;
        upload(area: Area, copy: &Path, hash: Hash, size: u64) -> String;
        delete(area: Area, id: &str, ver: &str, mark: &str) -> bool;
        release(area: Area, path: &Path) -> ();
    }
}

pub type Sync = Engine<Faulty, TestBin, Port, Asker>;

pub struct Device {
    pub name: usize,
    pub base: PathBuf,
    /// 通信の部品の記録と、受け取りの一時ファイル
    pub data: PathBuf,
    pub groups: [String; 2],
    url: String,
    later: Arc<AtomicI64>,
    limits: Limits,
    pub faults: Arc<Faults>,
    pub screen: Rc<RefCell<Screen>>,
    pub control: Shared,
    /// 次に件を書いた直後に落ちる
    pub die_after_write: Rc<Cell<bool>>,
    sent: Sent,
    pub link: Option<Rc<RefCell<Link>>>,
    pub engine: Option<Sync>,
}

impl Device {
    pub fn folder(&self, area: Area) -> PathBuf {
        self.base.join(folder_name(area))
    }
    /// `Link`、記録、`Engine` を開く
    pub fn open(&mut self) {
        let config = Config { data: self.data.clone(), groups: AREAS.into_iter().zip(self.groups.clone()).collect(), every: EVERY };
        let (url, faults, later) = (self.url.clone(), self.faults.clone(), self.later.clone());
        let syncs_before = self.faults.syncs.load(Ordering::SeqCst);
        let link = Link::open(
            config,
            Box::new(move || {
                let inner = Http::new(&url).map_err(|_| io::Error::other("url"))?;
                let net: Rc<dyn Net> = Rc::new(Bent { inner, faults });
                let outside: Rc<dyn Outside> = Rc::new(Clock { later });
                Ok((net, outside))
            }),
        )
        .unwrap();
        let link = Rc::new(RefCell::new(link));
        let mut store = Store::open(&self.base.join("state")).unwrap();
        let control = self.control.clone();
        store.before_write(Box::new(move || {
            step(&control, "store", None, false, || Ok(())).unwrap();
        }));
        let bin = TestBin::new(self.base.join("bin"), self.control.clone());
        let port = Port {
            link: link.clone(),
            control: self.control.clone(),
            faults: self.faults.clone(),
            syncs_before,
            die_after_write: self.die_after_write.clone(),
            sent: self.sent.clone(),
        };
        let random = Box::new(random_bytes);
        let mut engine = Engine::new(store, bin, port, Asker(self.screen.clone()), random);
        for area in AREAS {
            let root = self.folder(area);
            let mut disk = LocalDisk::open(&root).unwrap();
            disk.quiet = 0;
            let place = Place { os: Os::Linux, root: root.as_os_str().len(), path: 4000 };
            let settings = Settings { place, limits: self.limits, offset: 0, most: None, large: 20 << 20, large_wait: 600_000 };
            engine.add(area, Faulty { disk, control: self.control.clone(), shift: 0 }, settings);
        }
        self.link = Some(link);
        self.engine = Some(engine);
    }
    pub fn close(&mut self) {
        self.engine = None;
        self.link = None;
    }
    /// 控えは、件を書く前に進める決まり。新しいファイルを送った直後に落ちても、控えの行は、送った中身になっている
    fn check_sent(&self) {
        let Some((area, id, data)) = self.sent.borrow_mut().take() else { return };
        let store = Store::open(&self.base.join("state")).unwrap();
        let rows = store.space(area).rows().unwrap();
        let row = rows.iter().find(|(known, _)| known.as_str() == id).map(|(_, row)| eisdrive::node::write(&row.node));
        assert_eq!(row, Some(data), "書いた直後に落ちたら、控えが進んでいない");
    }
    /// 落ちて、開き直す
    pub fn restart(&mut self) {
        self.close();
        self.check_sent();
        self.faults.dead.store(false, Ordering::SeqCst);
        *self.faults.crash.lock().unwrap() = None;
        self.control.borrow_mut().crash = None;
        self.die_after_write.set(false);
        self.open();
    }
    pub fn link(&self) -> std::cell::Ref<'_, Link> {
        self.link.as_ref().unwrap().borrow()
    }
    /// 1回見る。途中で落ちたら、開き直して None
    pub fn look(&mut self, now: i64) -> Option<Report> {
        let engine = self.engine.as_mut().unwrap();
        let report = match catch_unwind(AssertUnwindSafe(|| engine.look(now))) {
            Ok(report) => Some(report),
            Err(payload) => {
                if !payload.is::<Crash>() {
                    resume_unwind(payload);
                }
                None
            }
        };
        if report.is_none() || self.faults.dead.load(Ordering::SeqCst) {
            self.restart();
            return None;
        }
        report
    }
    /// 通信用のスレッドが、これから `syncs` 回の同期を終えて、`done` になるまで待つ。`most` を過ぎたら、あきらめる
    pub fn wait_sync(&self, most: Duration, mut done: impl FnMut(&Link) -> bool) {
        if self.faults.offline.load(Ordering::SeqCst) {
            return;
        }
        let start = Instant::now();
        let want = self.faults.syncs.load(Ordering::SeqCst) + 2;
        self.link().wake().unwrap();
        while start.elapsed() < most && !self.faults.dead.load(Ordering::SeqCst) {
            if self.faults.syncs.load(Ordering::SeqCst) >= want && done(&self.link()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    /// ディスクの上の `dir` の中の、道と中身。フォルダは中身なし
    pub fn files(&self, dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
        let mut out = BTreeMap::new();
        walk(dir, "", &mut out);
        out
    }
    /// そろえるフォルダの中の、道と、中身と実行の印（`.eisdrive` は除く）。フォルダは `/` で終わる
    pub fn shape(&self, area: Area) -> BTreeMap<String, (String, bool)> {
        let root = self.folder(area);
        self.files(&root)
            .into_iter()
            .filter(|(path, _)| !path.starts_with(".eisdrive/"))
            .map(|(path, data)| {
                let exec = data.is_some() && fs::metadata(root.join(&path)).is_ok_and(|m| m.permissions().mode() & 0o100 != 0);
                let text = data.map(|d| label(&String::from_utf8_lossy(&d)).to_string()).unwrap_or_default();
                (normal(&path), (text, exec))
            })
            .collect()
    }
}

fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = format!("{rel}{}", entry.file_name().to_string_lossy());
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            out.insert(format!("{name}/"), None);
            walk(&entry.path(), &format!("{name}/"), out);
        } else if let Ok(data) = fs::read(entry.path()) {
            out.insert(name, Some(data));
        }
    }
}

// ---- 全部 ----

pub struct World {
    pub base: PathBuf,
    pub server: Server,
    pub devices: Vec<Device>,
    /// 本物の時計から、進めた分。どの端末も同じ
    later: Arc<AtomicI64>,
}

impl Drop for World {
    fn drop(&mut self) {
        for device in &mut self.devices {
            device.close();
        }
        self.server.stop();
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// 端末を登録して、同期する。まとまりがまだなければ、この端末が作る
fn register(server: &Server, person: &str, data: &Path, mine: &mut Option<String>, family: &mut Option<String>) {
    let code = issue_code(&server.db(), &Real, person).unwrap().unwrap().code;
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime(), async {
        let store = Rc::new(eiscloud_client::store::Store::open(data).unwrap());
        let http = Rc::new(Http::new(&server.url()).unwrap());
        let cloud = Cloud::open(store, http, Rc::new(System), Options::default()).await.unwrap();
        cloud.register(&code, "device").await.unwrap();
        cloud.sync().await;
        if mine.is_none() {
            *mine = Some(cloud.write(|w| w.create_group("drive", Scope::Private)).await.unwrap());
        }
        if family.is_none() {
            *family = Some(cloud.write(|w| w.create_group("drive", Scope::Family)).await.unwrap());
        }
        cloud.sync().await;
        assert_eq!(cloud.pending_count().unwrap(), 0);
    });
}

impl World {
    pub fn new(limits: Limits, seed: u64, log: &Log) -> World {
        let name: String = random_bytes().iter().map(|b| format!("{b:02x}")).collect();
        let base = std::env::temp_dir().join(format!("eisdrive-link-random-{name}"));
        fs::create_dir_all(&base).unwrap();
        let mut server = Server::new(&base);
        let people = {
            let db = server.db();
            [("one", true), ("two", false)].map(|(name, admin)| add_person(&db, &Real, name, admin, None).unwrap().unwrap())
        };
        server.start();
        let later: Arc<AtomicI64> = Arc::default();
        let (mut mine, mut family) = ([None, None], None);
        let devices: Vec<Device> = PEOPLE
            .iter()
            .enumerate()
            .map(|(n, &person)| {
                let base = base.join(n.to_string());
                for dir in ["mine", "family", "bin"] {
                    fs::create_dir_all(base.join(dir)).unwrap();
                }
                let base = base.canonicalize().unwrap();
                let data = base.join("data");
                register(&server, &people[person], &data, &mut mine[person], &mut family);
                let faults =
                    Faults { name: n, log: log.clone(), rng: AtomicU64::new(seed.wrapping_mul(31) + n as u64), ..Faults::default() };
                Device {
                    name: n,
                    base,
                    data,
                    groups: [mine[person].clone().unwrap(), family.clone().unwrap()],
                    url: server.url(),
                    later: later.clone(),
                    limits,
                    faults: Arc::new(faults),
                    screen: Rc::default(),
                    control: Rc::default(),
                    die_after_write: Rc::default(),
                    sent: Rc::default(),
                    link: None,
                    engine: None,
                }
            })
            .collect();
        let mut world = World { base, server, devices, later };
        for device in &mut world.devices {
            device.open();
            until("はじめられない", || {
                device.wait_sync(Duration::from_secs(1), |_| true);
                AREAS.into_iter().all(|area| device.engine.as_mut().unwrap().adopt(area).is_ok())
            });
        }
        world
    }
    pub fn now(&self) -> i64 {
        System.now() + self.later.load(Ordering::SeqCst)
    }
    pub fn pass(&self, ms: i64) {
        self.later.fetch_add(ms, Ordering::SeqCst);
    }
}

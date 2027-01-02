//! 設定画面の口（フォルダの一覧と、オン・オフの切り替え）を、回すアプリと本物のサーバーで通す

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eiscloud::accounts::{add_person, devices, issue_code, remove_device};
use eiscloud::db::{Db, Real};
use eiscloud::files::Files;
use eisdrive::gate::{Answer, Question};
use eisdrive::ports::{Ask, Bin};
use eisdrive_app::folders::RESERVE;
use eisdrive_app::pace::Times;
use eisdrive_app::{
    Area, Closed, Config, Folder, Front, Listing, Note, Options, Reason, Refused, Request, Signals, Status, Switch, Switched, connector,
    run, setup,
};
use tokio::sync::oneshot;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Temp {
        let mut name = [0; 8];
        eiscloud_client::outside::entropy(&mut name);
        let name: String = name.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("eisdrive-switch-{name}"));
        fs::create_dir_all(&dir).unwrap();
        Temp(dir.canonicalize().unwrap())
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Server {
    url: String,
    code: String,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}
impl Server {
    fn new(dir: &Path) -> Server {
        let db = dir.join("server.db").to_str().unwrap().to_owned();
        let code = {
            let db = Db::open(&db).unwrap();
            let person = add_person(&db, &Real, "one", true, None).unwrap().unwrap();
            issue_code(&db, &Real, &person).unwrap().unwrap().code
        };
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (stop, stopped) = oneshot::channel::<()>();
        let files = Files::new(dir.join("files"), 1 << 40, 0);
        let thread = std::thread::spawn(move || {
            let stopped = async move {
                let _ = stopped.await;
            };
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(eiscloud::http::run(db, files, "127.0.0.1", port, stopped)).unwrap();
        });
        wait("サーバー", || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
        Server { url: format!("http://127.0.0.1:{port}"), code, stop: Some(stop), thread: Some(thread) }
    }
}
impl Server {
    fn stop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait(what: &str, mut until: impl FnMut() -> bool) {
    let start = Instant::now();
    while !until() {
        assert!(start.elapsed() < Duration::from_secs(30), "待っても変わらない: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Default)]
struct Shown {
    status: Option<Status>,
    /// 最後に渡された一覧と、渡された回数
    listing: Option<Listing>,
    listings: usize,
    switched: Vec<Switched>,
    looks: usize,
    gate: Arc<Gate>,
}

struct Screen(Arc<Mutex<Shown>>);
/// 一覧を渡すところで、回すスレッドを待たせる。試験が持っている間は、先へ進まない
#[derive(Default)]
struct Gate {
    lock: Mutex<()>,
    entered: AtomicU64,
}
impl Front for Screen {
    fn status(&self, status: Status) {
        self.0.lock().unwrap().status = Some(status);
    }
    fn looked(&self, _: &[Note]) {
        self.0.lock().unwrap().looks += 1;
    }
    fn folders(&self, listing: &Listing) {
        let gate = self.0.lock().unwrap().gate.clone();
        gate.entered.fetch_add(1, Ordering::SeqCst);
        drop(gate.lock.lock().unwrap());
        let mut shown = self.0.lock().unwrap();
        assert!(shown.listing.as_ref() != Some(listing), "同じ一覧を渡し直した");
        shown.listing = Some(listing.clone());
        shown.listings += 1;
    }
    fn switched(&self, switched: &Switched) {
        self.0.lock().unwrap().switched.push(switched.clone());
    }
}
impl Ask for Screen {
    fn show(&self, _: &[&Question]) {}
    fn answers(&self) -> Vec<(u64, Answer)> {
        Vec::new()
    }
}

struct Trash(PathBuf, AtomicU64);
impl Bin for Trash {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        let at = self.0.join(self.1.fetch_add(1, Ordering::SeqCst).to_string());
        fs::rename(path, &at)?;
        Ok(at)
    }
}

struct App {
    signals: Signals,
    shown: Arc<Mutex<Shown>>,
    thread: JoinHandle<()>,
}
impl App {
    fn listing(&self) -> Option<Listing> {
        self.shown.lock().unwrap().listing.clone()
    }
    /// 「自分だけ」の、名前が `name` のフォルダ
    fn folder(&self, name: &str) -> Option<Folder> {
        let listing = self.listing()?;
        let mine = listing.into_iter().find(|a| a.area == Area::Mine)?;
        mine.folders.ok()?.into_iter().find(|f| f.name == name)
    }
    fn closed(&self) -> Option<Closed> {
        self.listing()?.first()?.folders.as_ref().err().copied()
    }
    fn until(&self, name: &str, switch: Switch) {
        wait(&format!("{switch:?}"), || self.folder(name).is_some_and(|f| f.switch == switch));
    }
    /// 頼んで、結果を待つ
    fn switch(&self, name: &str, on: bool) -> Result<(), Refused> {
        let id = self.folder(name).unwrap().id;
        self.ask(&id, on)
    }
    fn ask(&self, id: &str, on: bool) -> Result<(), Refused> {
        let before = self.shown.lock().unwrap().switched.len();
        self.signals.switch(Area::Mine, id, on);
        wait("結果", || self.shown.lock().unwrap().switched.len() > before);
        let switched = self.shown.lock().unwrap().switched[before].clone();
        assert_eq!((switched.id.to_string(), switched.on), (id.to_owned(), on));
        switched.result
    }
    fn quit(self) -> Vec<Switched> {
        self.signals.quit();
        self.thread.join().unwrap();
        std::mem::take(&mut self.shown.lock().unwrap().switched)
    }
}

/// 端末1台。`free` は、ディスクの空き（`u64::MAX` なら調べられない）
struct Pc {
    // 落とす順。サーバーを止めてから、フォルダを消す
    server: Server,
    dir: Temp,
    free: Arc<AtomicU64>,
}
impl Pc {
    fn new() -> Pc {
        Pc::with(false)
    }
    /// `family` なら、「家族」のまとまりも作る
    fn with(family: bool) -> Pc {
        let dir = Temp::new();
        let server = Server::new(&dir.0);
        let (folder, data) = (dir.0.join("folders"), dir.0.join("data"));
        let request = Request { url: &server.url, code: &server.code, name: "device", folder: &folder, data: &data, create_family: family };
        setup(&request, &connector()).unwrap();
        fs::create_dir(dir.0.join("bin")).unwrap();
        Pc { server, dir, free: Arc::new(AtomicU64::new(1 << 50)) }
    }
    fn path(&self, path: &str) -> PathBuf {
        self.dir.0.join("folders/自分だけ").join(path)
    }
    fn write(&self, path: &str, text: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.path(path)).ok()
    }
    fn open(&self) -> App {
        let data = self.dir.0.join("data");
        let config = Config::load(&data).unwrap().unwrap();
        let (signals, shown) = (Signals::default(), Arc::new(Mutex::new(Shown::default())));
        let free = self.free.clone();
        let options = Options {
            every: 100,
            quiet: 200,
            confirm: 1500,
            offline_after: 700,
            retry: (300, 1000),
            times: Times { gather: 100, most: 1000, ..Times::default() },
            free: Arc::new(move |_| match free.load(Ordering::SeqCst) {
                u64::MAX => Err(io::ErrorKind::Unsupported.into()),
                free => Ok(free),
            }),
            ..Options::new(data)
        };
        let (running, screen) = (signals.clone(), shown.clone());
        let trash = Trash(self.dir.0.join("bin"), AtomicU64::new(0));
        let thread = std::thread::spawn(move || run(&config, &options, &running, trash, Screen(screen.clone()), &Screen(screen)));
        App { signals, shown, thread }
    }
    /// `a/`（中に `in/`）と `b/` を置いて開き、送り終えるまで待つ
    fn synced(&self) -> App {
        self.write("a/x", "xxxx");
        self.write("a/in/y", "yy");
        self.write("b/z", "z");
        let app = self.open();
        app.signals.show_folders();
        // ファイル監視の代わり
        app.signals.folder_changed();
        wait("送り終える", || {
            app.folder("a").is_some_and(|f| f.size == 6)
                && app.folder("b").is_some_and(|f| f.size == 1)
                && app.shown.lock().unwrap().status == Some(Status::Synced)
        });
        app
    }
}

#[test]
fn オフにすると手元から消え_オンで戻る() {
    let pc = Pc::new();
    let app = pc.synced();
    assert_eq!(app.switch("a", false), Ok(()));
    app.until("a", Switch::Off);
    assert!(!pc.path("a").exists());
    assert_eq!(pc.read("b/z").as_deref(), Some("z"));
    // サーバーには残る
    assert_eq!(app.folder("a").unwrap().size, 6);
    assert_eq!(app.folder("in").unwrap().switch, Switch::UpperOff);
    assert_eq!(app.switch("in", true), Err(Refused::UpperOff));
    assert_eq!(app.ask("never", false), Err(Refused::Gone));
    app.quit();

    // 開き直しても、オフのまま
    let app = pc.open();
    app.signals.show_folders();
    app.until("a", Switch::Off);
    assert!(!pc.path("a").exists());
    assert_eq!(app.switch("a", true), Ok(()));
    wait("戻る", || pc.read("a/x").as_deref() == Some("xxxx") && pc.read("a/in/y").as_deref() == Some("yy"));
    app.until("a", Switch::On);
    app.quit();
}

#[test]
fn 中のフォルダだけオフ_閉じた画面には渡さない() {
    let pc = Pc::new();
    let app = pc.synced();
    assert_eq!(app.switch("in", false), Ok(()));
    app.until("in", Switch::Off);
    assert!(!pc.path("a/in").exists());
    assert_eq!(pc.read("a/x").as_deref(), Some("xxxx"));
    assert_eq!(app.folder("a").unwrap().switch, Switch::On);

    // 開いているときにもう一度開いても、何もしない（同じ一覧を渡し直すと、[`Screen`] が落ちる）
    app.signals.show_folders();
    app.signals.folder_changed();
    let looks = app.shown.lock().unwrap().looks;
    wait("見直す", || app.shown.lock().unwrap().looks > looks + 1);

    app.signals.hide_folders();
    let before = app.shown.lock().unwrap().listings;
    pc.write("b/new", "new");
    app.signals.folder_changed();
    let looks = app.shown.lock().unwrap().looks;
    wait("見直す", || app.shown.lock().unwrap().looks > looks + 1);
    assert_eq!(app.shown.lock().unwrap().listings, before);
    app.quit();
}

#[test]
fn 空きが足りなければ_戻さない() {
    let pc = Pc::new();
    let app = pc.synced();
    assert_eq!(app.switch("a", false), Ok(()));
    app.until("a", Switch::Off);
    pc.free.store(RESERVE + 5, Ordering::SeqCst);
    assert_eq!(app.switch("a", true), Err(Refused::NoSpace { need: RESERVE + 6, free: RESERVE + 5 }));
    pc.free.store(u64::MAX, Ordering::SeqCst);
    assert_eq!(app.switch("a", true), Err(Refused::SpaceUnknown));
    assert_eq!(app.folder("a").unwrap().switch, Switch::Off);
    assert!(!pc.path("a").exists());
    pc.free.store(RESERVE + 6, Ordering::SeqCst);
    assert_eq!(app.switch("a", true), Ok(()));
    app.until("a", Switch::On);
    app.quit();
}

#[test]
fn 一時停止中の頼みは断る() {
    let pc = Pc::new();
    let app = pc.synced();
    let id = app.folder("a").unwrap().id;
    app.signals.pause();
    wait("止まる", || app.closed() == Some(Closed::Paused));
    assert_eq!(app.ask(&id, false), Err(Refused::NotRunning));
    app.signals.resume();
    app.until("a", Switch::On);
    assert_eq!(pc.read("a/x").as_deref(), Some("xxxx"));

    // 頼んですぐの一時停止は、頼みを適用してから止まる
    app.signals.switch(Area::Mine, id.clone(), false);
    app.signals.pause();
    wait("止まる", || app.closed() == Some(Closed::Paused));
    assert_eq!(app.shown.lock().unwrap().switched.last().unwrap().result, Ok(()));
    app.quit();
}

#[test]
fn 頼みの直後に終了しても_記録は残る() {
    let pc = Pc::new();
    let app = pc.synced();
    app.signals.switch(Area::Mine, app.folder("a").unwrap().id, false);
    let switched = app.quit();
    assert_eq!(switched.iter().map(|s| s.result).collect::<Vec<_>>(), [Ok(())]);

    let app = pc.open();
    app.signals.show_folders();
    app.until("a", Switch::Off);
    assert!(!pc.path("a").exists());
    app.quit();
}

#[test]
fn オフの記録が読めなければ_何も消さずに止まる() {
    let pc = Pc::new();
    let app = pc.synced();
    let id = app.folder("b").unwrap().id;
    assert_eq!(app.switch("a", false), Ok(()));
    app.until("a", Switch::Off);
    app.quit();
    let db = rusqlite::Connection::open(pc.dir.0.join("data/state/drive.db")).unwrap();
    assert_eq!(db.execute("UPDATE offs SET stage = 9", []).unwrap(), 1);
    drop(db);

    let app = pc.open();
    app.signals.show_folders();
    wait("伝わる", || app.closed() == Some(Closed::Records));
    wait("止まる", || app.shown.lock().unwrap().status == Some(Status::Stopped(Reason::Records)));
    assert_eq!(app.ask(&id, false), Err(Refused::Records));
    assert_eq!(pc.read("b/z").as_deref(), Some("z"));
    app.quit();
}

#[test]
fn つながらないまま開くと_はじめの同期が終わっていないと伝える() {
    let mut pc = Pc::new();
    let app = pc.synced();
    let id = app.folder("a").unwrap().id;
    app.quit();
    pc.server.stop();

    let app = pc.open();
    app.signals.show_folders();
    wait("伝わる", || app.closed() == Some(Closed::NotReady));
    assert_eq!(app.ask(&id, false), Err(Refused::NotReady));
    wait("つながらない", || app.shown.lock().unwrap().status == Some(Status::Stopped(Reason::Offline)));
    assert_eq!(app.closed(), Some(Closed::NotReady));
    assert_eq!(pc.read("a/x").as_deref(), Some("xxxx"));
    app.quit();
}

/// 回すスレッドを、見直しのあとの一覧を渡すところで待たせて、その間に端末の登録を外す。`then` は、その間に頼むこと
fn removed_while_waiting(pc: &Pc, app: &App, then: impl FnOnce()) {
    let gate = app.shown.lock().unwrap().gate.clone();
    let held = gate.lock.lock().unwrap();
    let entered = gate.entered.load(Ordering::SeqCst);
    app.signals.switch(Area::Mine, app.folder("a").unwrap().id, false);
    wait("待たせる", || gate.entered.load(Ordering::SeqCst) > entered);
    let db = Db::open(pc.dir.0.join("server.db").to_str().unwrap()).unwrap();
    for device in devices(&db, None).unwrap() {
        assert!(remove_device(&db, &device.id, None).unwrap());
    }
    // 通信用のスレッドが気づくまで（100ms ごとに同期する）
    std::thread::sleep(Duration::from_secs(2));
    then();
    drop(held);
}

#[test]
fn 登録が外れたあとの終了では_切り替えを書かない() {
    let pc = Pc::new();
    let app = pc.synced();
    let b = app.folder("b").unwrap().id;
    removed_while_waiting(&pc, &app, || {
        app.signals.switch(Area::Mine, b.clone(), false);
        app.signals.quit();
    });
    let switched = app.quit();
    assert_eq!(switched.last().map(|s| (&*s.id, s.result)), Some((&*b, Err(Refused::NotRunning))));
    let db = rusqlite::Connection::open(pc.dir.0.join("data/state/drive.db")).unwrap();
    // 待たせる前に頼んだ a の分だけ
    assert_eq!(db.query_row("SELECT count(*) FROM offs", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
}

#[test]
fn 登録が外れたあとに画面を開き直すと_変えられないと伝える() {
    let pc = Pc::new();
    let app = pc.synced();
    let mut before = 0;
    removed_while_waiting(&pc, &app, || {
        before = app.shown.lock().unwrap().listings;
        app.signals.hide_folders();
        app.signals.show_folders();
    });
    // 待たせていた一覧の次が、開き直した画面の一覧
    wait("一覧", || app.shown.lock().unwrap().listings > before + 1);
    assert_eq!(app.closed(), Some(Closed::Stopped(Reason::Unregistered)));
    app.quit();
}

#[test]
fn ほかのまとまりが同期を終えていなければ_取ってくるものがあるフォルダは戻さない() {
    let pc = Pc::with(true);
    fs::create_dir(pc.path("empty")).unwrap();
    let app = pc.synced();
    wait("空のフォルダ", || app.folder("empty").is_some());
    for name in ["a", "empty"] {
        assert_eq!(app.switch(name, false), Ok(()));
        app.until(name, Switch::Off);
    }
    app.quit();
    // サーバーにないまとまりにすると、「家族」だけがいつまでも、はじめの同期を終えない
    let file = pc.dir.0.join("data/config");
    let text = fs::read_to_string(&file).unwrap();
    let family = text.lines().find(|l| l.starts_with("family ")).unwrap();
    let last = if family.ends_with('0') { "1" } else { "0" };
    fs::write(&file, text.replace(family, &format!("{}{last}", &family[..family.len() - 1]))).unwrap();

    let app = pc.open();
    app.signals.show_folders();
    app.until("a", Switch::Off);
    assert_eq!(app.listing().unwrap()[1].folders, Err(Closed::NotReady));
    assert_eq!(app.switch("a", true), Err(Refused::NotReady));
    assert_eq!(app.folder("a").unwrap().switch, Switch::Off);
    assert_eq!(app.switch("empty", true), Ok(()));
    app.quit();
}

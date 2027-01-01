//! `drive-app/` の回すアプリを、本物の通信で動かす端末。標準入力の1行を1つの頼みごととして、1行ずつ答える。
//! test/drive-app.test.ts が、本物のサーバーにつなぎ、強制終了する。ゴミ箱はフォルダで代わりにする
//!
//!     eisdrive-app-device <フォルダ> <サーバー>
//!
//! <フォルダ> の中の `folders/` が、そろえる親のフォルダ。データは `data/`、ゴミ箱は `bin/`。
//! フォルダの見張りは、短い間隔で一覧を比べて代わりにする。
//! `run slow` は、合図から見直すまでを長くする（見直す前の様子を見る）。`history` は、前に聞いてから見せた様子。
//! `run patient` は、35 秒後にあたる確認を、試験の間には来ない先にする。
//! `run plain` は、間隔を本番の値にして、見張りを置かない（何もない間のメモリと CPU を測る）

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher as _};
use std::io::{self, BufRead as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use eiscloud_client::bodies::Body;
use eiscloud_client::http::{Http, System};
use eiscloud_client::outside::{Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted, clock};
use eisdrive::gate::{Answer, Question};
use eisdrive::ports::{Ask, Bin};
use eisdrive_app::pace::Times;
use eisdrive_app::{Config, Connector, Front, Note, Options, Request, Signals, Status, run, setup};

/// 次にそこを通ったら、強制終了する。`BREAK` は、通信用のスレッドを止める。`STALL` は、送る途中で止まる
const SEND: u8 = 1;
const TRASH: u8 = 2;
const GROUP: u8 = 3;
const BREAK: u8 = 4;
/// 次の2つ目より後の部分は、返事が来ないまま待つ。そこまで来たら `STALLED`
const STALL: u8 = 5;
const STALLED: u8 = 6;

type Die = Arc<AtomicU8>;

struct Dying {
    inner: Http,
    die: Die,
}
impl Net for Dying {
    fn call<'a>(&'a self, path: &'a str, key: Option<&'a str>, body: String) -> Later<'a, Result<Reply, Offline>> {
        if self.die.compare_exchange(BREAK, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            panic!("通信用のスレッドを止める試験");
        }
        // まとまりを作る書き込みを、サーバーが受け取った直後
        let group = path == "/v1/sync" && body.contains("\"drive\"");
        Box::pin(async move {
            let reply = self.inner.call(path, key, body).await;
            if group && self.die.load(Ordering::SeqCst) == GROUP {
                std::process::abort();
            }
            reply
        })
    }
    fn send<'a>(&'a self, key: &'a str, part: PartInfo<'a>, body: Body, sent: &'a dyn Fn(u64)) -> Later<'a, Result<Reply, Offline>> {
        // 1つ目の部分は送り終えている
        if part.part > 0 && self.die.load(Ordering::SeqCst) == SEND {
            std::process::abort();
        }
        if part.part > 0 && self.die.compare_exchange(STALL, STALLED, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            return Box::pin(std::future::pending());
        }
        self.inner.send(key, part, body, sent)
    }
    fn receive<'a>(&'a self, key: &'a str, file: Wanted<'a>, from: u64) -> Later<'a, Result<Received, Offline>> {
        self.inner.receive(key, file, from)
    }
}

struct Trash {
    dir: PathBuf,
    next: Cell<u32>,
    die: Die,
}
impl Bin for Trash {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        if self.die.load(Ordering::SeqCst) == TRASH {
            std::process::abort();
        }
        loop {
            self.next.set(self.next.get() + 1);
            let at = self.dir.join(self.next.get().to_string());
            if !at.exists() {
                fs::rename(path, &at)?;
                return Ok(at);
            }
        }
    }
}

/// アプリのスレッドと、標準入力のスレッドで分け合うもの
#[derive(Default)]
struct Shown {
    status: Option<Status>,
    history: Vec<String>,
    looks: u64,
    notes: usize,
    questions: Vec<Question>,
    answers: Vec<(u64, Answer)>,
}

struct Screen(Arc<Mutex<Shown>>);
impl Front for Screen {
    fn status(&self, status: Status) {
        let mut shown = self.0.lock().expect("ロック");
        shown.status = Some(status);
        shown.history.push(name(status));
    }
    fn looked(&self, notes: &[Note]) {
        let mut shown = self.0.lock().expect("ロック");
        shown.looks += 1;
        shown.notes = notes.len();
    }
}
impl Ask for Screen {
    fn show(&self, questions: &[&Question]) {
        self.0.lock().expect("ロック").questions = questions.iter().map(|&q| q.clone()).collect();
    }
    fn answers(&self) -> Vec<(u64, Answer)> {
        std::mem::take(&mut self.0.lock().expect("ロック").answers)
    }
}

fn connector(die: &Die) -> Connector {
    let die = die.clone();
    Arc::new(move |url| {
        let inner = Http::new(url).map_err(|_| io::Error::other("url"))?;
        let net: Rc<dyn Net> = Rc::new(Dying { inner, die: die.clone() });
        let outside: Rc<dyn Outside> = Rc::new(System);
        Ok((net, outside))
    })
}

/// フォルダの中の、名前と姿をまとめた値
fn look_over(dir: &Path, hasher: &mut DefaultHasher) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        if entry.file_name() == ".eisdrive" {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        (entry.file_name(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec()).hash(hasher);
        if meta.is_dir() {
            look_over(&entry.path(), hasher);
        }
    }
}

struct App {
    signals: Signals,
    shown: Arc<Mutex<Shown>>,
    thread: Option<JoinHandle<()>>,
}

fn start(base: &Path, die: &Die, offset: &Arc<AtomicI64>, mode: &[&str]) -> Result<App, String> {
    let (plain, slow, patient) = (mode == ["plain"], mode == ["slow"], mode == ["patient"]);
    let data = base.join("data");
    let config = Config::load(&data).map_err(|e| e.to_string())?.ok_or("使い始めていない")?;
    fs::create_dir_all(base.join("bin")).map_err(|e| e.to_string())?;
    let (signals, shown) = (Signals::default(), Arc::new(Mutex::new(Shown::default())));
    let (folder, watching) = (config.folder.clone(), signals.clone());
    std::thread::spawn(move || {
        if plain {
            return;
        }
        let mut before = 0;
        loop {
            let mut hasher = DefaultHasher::new();
            look_over(&folder, &mut hasher);
            if std::mem::replace(&mut before, hasher.finish()) != before {
                watching.folder_changed();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let (running, screen, die, offset) = (signals.clone(), shown.clone(), die.clone(), offset.clone());
    let bin = base.join("bin");
    let thread = std::thread::spawn(move || {
        let fast = Options {
            connect: connector(&die),
            clock: Arc::new(move || clock() + offset.load(Ordering::SeqCst)),
            every: 100,
            quiet: 200,
            confirm: if patient { 600_000 } else { 1500 },
            offline_after: 700,
            retry: (300, 1000),
            times: Times { gather: if slow { 3000 } else { 100 }, most: if slow { 3000 } else { 1000 }, ..Times::default() },
            ..Options::new(data.clone())
        };
        let options = if plain { Options { connect: fast.connect, ..Options::new(data) } } else { fast };
        let trash = Trash { dir: bin, next: Cell::new(0), die };
        run(&config, &options, &running, trash, Screen(screen.clone()), &Screen(screen));
    });
    Ok(App { signals, shown, thread: Some(thread) })
}

fn name(status: Status) -> String {
    format!("{status:?}").replace(' ', "")
}

/// 様子、見直した回数、知らせの数、質問（番号:話題:件数）
fn state(shown: &Shown) -> String {
    let status = shown.status.map_or_else(|| "None".into(), name);
    let questions: Vec<String> = shown.questions.iter().map(|q| format!("{}:{:?}:{}", q.no, q.topic, q.ids.len())).collect();
    let questions = if questions.is_empty() { "-".into() } else { questions.join(",") };
    format!("{status} {} {} {questions}", shown.looks, shown.notes)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(base), Some(url)) = (args.next(), args.next()) else { panic!("フォルダと、サーバー") };
    let base = PathBuf::from(base);
    let (die, offset) = (Die::default(), Arc::new(AtomicI64::new(0)));
    let mut app: Option<App> = None;
    println!("ready");
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let words: Vec<&str> = line.split(' ').collect();
        let answer = match words[..] {
            // サーバーの URL を替えて呼ぶ
            ["setup-at", at, code] => {
                let (folder, data) = (base.join("folders"), base.join("data"));
                let request = Request { url: at, code, name: "device", folder: &folder, data: &data, create_family: false };
                setup(&request, &connector(&die)).map(|_| "ok".into()).map_err(|e| e.to_string())
            }
            ["setup", code, ref rest @ ..] => {
                let (folder, data) = (base.join("folders"), base.join("data"));
                let request = Request { url: &url, code, name: "device", folder: &folder, data: &data, create_family: rest == ["family"] };
                setup(&request, &connector(&die)).map(|_| "ok".into()).map_err(|e| e.to_string())
            }
            ["run", ref rest @ ..] => start(&base, &die, &offset, rest).map(|started| {
                app = Some(started);
                "ok".into()
            }),
            ["state"] => Ok(state(&app.as_ref().expect("run").shown.lock().expect("ロック"))),
            ["history"] => {
                let mut shown = app.as_ref().expect("run").shown.lock().expect("ロック");
                Ok(std::mem::take(&mut shown.history).join(";"))
            }
            ["answer", no, answer] => {
                let app = app.as_ref().expect("run");
                let answer = if answer == "allow" { Answer::Allow } else { Answer::Restore };
                app.shown.lock().expect("ロック").answers.push((no.parse().expect("番号"), answer));
                app.signals.answered();
                Ok("ok".into())
            }
            // 見直しの時計を進める
            ["later", ms] => {
                offset.fetch_add(ms.parse().expect("数"), Ordering::SeqCst);
                if let Some(app) = &app {
                    app.signals.folder_changed();
                }
                Ok("ok".into())
            }
            ["die", at] => {
                let at = match at {
                    "send" => SEND,
                    "trash" => TRASH,
                    "group" => GROUP,
                    "break" => BREAK,
                    "stall" => STALL,
                    _ => panic!("知らない場所"),
                };
                die.store(at, Ordering::SeqCst);
                Ok("ok".into())
            }
            // `answer` のすぐあとに `pause` を続けて送れる
            ["pause"] => {
                app.as_ref().expect("run").signals.pause();
                Ok("ok".into())
            }
            ["resume"] => {
                app.as_ref().expect("run").signals.resume();
                Ok("ok".into())
            }
            ["stalled"] => Ok((die.load(Ordering::SeqCst) == STALLED).to_string()),
            ["quit"] => {
                let mut app = app.take().expect("run");
                app.signals.quit();
                app.thread.take().expect("1回だけ").join().map(|()| "ok".into()).map_err(|_| "panic".into())
            }
            _ => panic!("知らない頼みごと"),
        };
        println!("{}", answer.unwrap_or_else(|e| format!("error {e}")));
    }
}

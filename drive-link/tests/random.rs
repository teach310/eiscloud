//! eisdrive の部品を全部本物でつなぎ、乱数の操作と障害を混ぜて、本人の中身が1つも失われないことと、
//! 最後に全部の端末が同じになることを確かめる。土台は `world/`、本人の操作は `drive-sync/tests/common/book.rs`。
//!
//! `LINK_SEEDS=200 cargo test -p eisdrive-link --release --test random` で長く回せる。`LINK_SEED=<種>` で、1つだけ回す。
//! `LINK_FROM` は、はじめの種。`LINK_STEPS` は、荒らす長さ。`LINK_TRACE` を付けると、したことをその場で出す。
//! 通信は別のスレッドで、本物の時間で進むので、同じ種でも、まったく同じにはならない。失敗は、操作と障害の記録を出す。
//!
//! サーバーを控えから戻す場合は、入れていない（「送れなかった分」に、手で片づけるものが残る決まりのため）。

#[path = "../../drive-sync/tests/common/mod.rs"]
mod sync;
mod world;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use eisdrive::gate::{Answer, Limits};
use eisdrive_disk::write::Journal;
use eisdrive_link::Area;
use eisdrive_store::Store;
use sync::Rng;
use sync::book::{Book, KEEP};
use world::{AREAS, Log, PEOPLE, World};

/// 2人目の「自分だけ」に置く中身。1人目の端末の、どこにも出てはいけない
const SECRET: &str = "himitsu-of-the-second-person";
const KEPT: [&str; 2] = ["keep-mine", "keep-family"];

struct Run {
    world: World,
    book: Rc<RefCell<Book>>,
    rng: Rng,
    log: Log,
    steps: usize,
}

impl Run {
    fn new(seed: u64, log: Log) -> Result<Run, String> {
        let mut rng = Rng(seed);
        let limits = if rng.one_in(3) { Limits { files: 2, few: 1, ..Limits::default() } } else { Limits::default() };
        let big = if rng.one_in(3) { 6 } else { 0 };
        let world = World::new(limits, seed, &log);
        let book = Book { rng: Rng(seed ^ 0x5eed), big, ..Book::default() };
        fs::write(world.devices[0].folder(Area::Mine).join(KEEP), KEPT[0]).unwrap();
        fs::write(world.devices[0].folder(Area::Family).join(KEEP), KEPT[1]).unwrap();
        fs::write(world.devices[2].folder(Area::Mine).join(KEEP), SECRET).unwrap();
        let steps = number("LINK_STEPS").unwrap_or(80) as usize;
        let mut run = Run { world, book: Rc::new(RefCell::new(book)), rng, log, steps };
        run.settle().map_err(|e| format!("はじめ: {e}"))?;
        Ok(run)
    }
    fn roots(&self, d: usize) -> Vec<PathBuf> {
        AREAS.map(|a| self.world.devices[d].folder(a)).to_vec()
    }
    /// 本人の操作の記録を、障害の記録と同じ所へ、起きた順に移す
    fn note(&self) {
        for line in std::mem::take(&mut self.book.borrow_mut().log) {
            self.log.push(line);
        }
    }
    fn chaos(&mut self) {
        for d in 0..self.world.devices.len() {
            let (book, roots, log) = (self.book.clone(), self.roots(d), self.log.clone());
            let device = &self.world.devices[d];
            device.control.borrow_mut().meddle = Some(Box::new(move |call, path| {
                if let Some(path) = path {
                    book.borrow_mut().meddle(d, call, &roots, path);
                    for line in std::mem::take(&mut book.borrow_mut().log) {
                        log.push(line);
                    }
                }
            }));
            device.faults.on.store(true, Ordering::SeqCst);
        }
        for _ in 0..self.rng.below(self.steps) + 5 {
            let d = self.rng.below(self.world.devices.len());
            match self.rng.below(17) {
                0..=5 => {
                    let roots = self.roots(d);
                    self.book.borrow_mut().user(d, &roots);
                    self.note();
                }
                6 => {
                    let offline = &self.world.devices[d].faults.offline;
                    let now = !offline.load(Ordering::SeqCst) && self.rng.one_in(2);
                    offline.store(now, Ordering::SeqCst);
                    self.log.push(format!("{d}: {}", if now { "つながらない" } else { "つながる" }));
                }
                7 => {
                    let device = &self.world.devices[d];
                    let question = device.screen.borrow().shown.first().map(|q| q.no);
                    if let Some(no) = question {
                        let answer = if self.rng.one_in(2) { Answer::Allow } else { Answer::Restore };
                        device.screen.borrow_mut().answers.push((no, answer));
                        self.log.push(format!("{d}: 答える {answer:?}"));
                    }
                }
                8 => {
                    if self.rng.one_in(6) {
                        // フォルダが古い時点に戻った
                        let id = self.world.devices[d].folder(Area::Mine).join(".eisdrive/id");
                        let mark = fs::read_to_string(&id).unwrap();
                        let (terminal, count) = mark.trim().split_once(' ').unwrap();
                        fs::write(&id, format!("{terminal} {}\n", count.parse::<u64>().unwrap() + 3)).unwrap();
                        self.log.push(format!("{d}: 控えが古くなる"));
                    }
                    // ときどき大きく進めて、断られた分を捨てる時刻を過ぎる
                    let most = if self.rng.one_in(4) { 4_000_000 } else { 40_000 };
                    let past = self.rng.below(most) as i64;
                    self.world.pass(past);
                    self.log.push(format!("時間 {past}"));
                }
                9 => {
                    if self.rng.one_in(3) {
                        self.log.push("サーバーを止めて、動かし直す".into());
                        self.world.server.stop();
                        if self.rng.one_in(2) {
                            let roots = self.roots(d);
                            self.book.borrow_mut().user(d, &roots);
                            self.note();
                            let now = self.world.now();
                            self.look(d, now);
                        }
                        self.world.server.start();
                    } else if self.rng.one_in(2) {
                        // 開き直して、同期を待たずに見る
                        self.log.push(format!("{d}: 開き直す"));
                        self.world.devices[d].restart();
                        let now = self.world.now();
                        self.look(d, now);
                    }
                }
                10 | 11 => self.world.devices[d].wait_sync(Duration::from_millis(100), |_| true),
                _ => {
                    let now = self.world.now();
                    if self.rng.one_in(4) {
                        let after = self.rng.one_in(2);
                        let device = &self.world.devices[d];
                        if self.rng.one_in(2) {
                            let n = 1 + self.rng.below(60) as u64;
                            let mut control = device.control.borrow_mut();
                            control.crash = Some((control.calls + n, after));
                            self.log.push(format!("{d}: {n} 回目の呼び出しで落ちる（あと {after}）"));
                        } else {
                            let n = 1 + self.rng.below(3) as u64;
                            let at = device.faults.calls.load(Ordering::SeqCst) + n;
                            *device.faults.crash.lock().unwrap() = Some((at, after));
                            self.log.push(format!("{d}: {n} 回目の通信で落ちる（あと {after}）"));
                        }
                    }
                    if self.rng.one_in(5) {
                        // 書いた直後に落ちて、次に見る前に、本人が何かする
                        self.world.devices[d].die_after_write.set(true);
                        self.look(d, now);
                        if !self.world.devices[d].die_after_write.replace(false) {
                            let roots = self.roots(d);
                            self.book.borrow_mut().user(d, &roots);
                            self.note();
                        }
                    } else {
                        self.look(d, now);
                    }
                }
            }
        }
        // 落ちる仕掛けが残っていれば、外す。通信で止まったままなら、開き直す
        for device in &mut self.world.devices {
            let mut control = device.control.borrow_mut();
            (control.meddle, control.crash) = (None, None);
            drop(control);
            device.faults.on.store(false, Ordering::SeqCst);
            device.faults.offline.store(false, Ordering::SeqCst);
            *device.faults.crash.lock().unwrap() = None;
            if device.faults.dead.load(Ordering::SeqCst) {
                device.restart();
            }
        }
    }
    fn look(&mut self, d: usize, now: i64) {
        match self.world.devices[d].look(now) {
            Some(report) => {
                self.world.devices[d].control.borrow_mut().crash = None;
                let asked = self.world.devices[d].screen.borrow().shown.len();
                self.log.push(format!("{d}: 見直し {} {:?} {:?}、質問 {asked}", report.done, report.folders, report.notes));
            }
            None => self.log.push(format!("{d}: 落ちた")),
        }
    }
    /// 全部つないで、することがなくなるまで回す。質問には「消してよい」と答える。落ち着かなければ、様子を返す
    fn settle(&mut self) -> Result<(), String> {
        // 失敗した動きと、断られた分の、次に試すまでの間を過ぎてから
        self.world.pass(3_700_000);
        let mut quiet = 0;
        let mut last = String::new();
        let mut fetched = vec![BTreeMap::new(); self.world.devices.len()];
        for _ in 0..150 {
            self.world.pass(40_000);
            let mut any = false;
            for d in 0..self.world.devices.len() {
                let sent = |link: &eisdrive_link::Link| link.pending().unwrap() == 0;
                self.world.devices[d].wait_sync(Duration::from_millis(500), sent);
                let now = self.world.now();
                let report = self.world.devices[d].look(now);
                self.world.devices[d].wait_sync(Duration::from_millis(500), sent);
                let Some(report) = report else {
                    any = true;
                    continue;
                };
                let device = &self.world.devices[d];
                let old = AREAS.iter().any(|&a| !device.files(&device.folder(a).join(".eisdrive/old")).is_empty());
                // 受け取りが進んでいる。使われなくなった受け取りは、途中のものも残る決まりなので、変わったかで見る
                let now = device.files(&device.data.join("fetch"));
                let now: BTreeMap<String, usize> = now.into_iter().map(|(name, data)| (name, data.map_or(0, |d| d.len()))).collect();
                let fetching = now != fetched[d];
                fetched[d] = now;
                let pending = device.link().pending().map_err(|e| format!("{d}: 通信のスレッドが止まった: {e}"))?;
                let held = device.link().held().map_err(|e| e.to_string())?;
                let mut screen = device.screen.borrow_mut();
                let answers: Vec<_> = screen.shown.iter().map(|q| (q.no, Answer::Allow)).collect();
                if report.done > 0 || !answers.is_empty() || old || fetching || pending > 0 || !held.is_empty() {
                    any = true;
                    let done = report.done;
                    last = format!(
                        "{d}: {done} 個、old {old}、受け取り中 {fetching}、未送信 {pending}、送れなかった分 {held:?}、質問 {}、{:?} {:?}",
                        answers.len(),
                        report.folders,
                        report.notes
                    );
                    // 断られた分を捨てる仕事は、本物の時間で1秒ごとに動く
                    if !held.is_empty() {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                if !answers.is_empty() {
                    self.log.push(format!("{d}: そろえる間に {} 個に答える", answers.len()));
                }
                screen.answers = answers;
            }
            quiet = if any { 0 } else { quiet + 1 };
            // 消すのを保留する時間（2分）より長く、何もないこと
            if quiet == 4 {
                return Ok(());
            }
        }
        Err(format!("落ち着かない: {last}"))
    }
    fn check(&mut self) -> Result<(), String> {
        self.log.push("そろえる".into());
        self.settle()?;
        // 1. 同じまとまりのフォルダは、同じ
        let shapes: Vec<_> = self.world.devices.iter().map(|d| AREAS.map(|a| d.shape(a))).collect();
        for (area, name) in [(0, "自分だけ"), (1, "家族")] {
            for i in 0..shapes.len() {
                for j in i + 1..shapes.len() {
                    if (area == 1 || PEOPLE[i] == PEOPLE[j]) && shapes[i][area] != shapes[j][area] {
                        return Err(format!("{name}: {i} と {j} の形が違う\n{:?}\n{:?}", shapes[i][area], shapes[j][area]));
                    }
                }
            }
        }
        // 本人が写しても動かしてもいない中身が、1つのまとまりに2つ残らない
        // （中身はどれも違うので、2つあれば、写しが勝手に増えた）
        for (i, areas) in shapes.iter().enumerate() {
            for shape in areas {
                let mut seen = HashSet::new();
                for (path, (body, _)) in shape {
                    if !path.ends_with('/') && !seen.insert(body) && !self.book.borrow().twice.contains(body) {
                        return Err(format!("{i}: 同じ中身が2つある {path}"));
                    }
                }
            }
        }
        // 2. 本人が作った中身は、フォルダ、サーバーの履歴、ゴミ箱のどれかにある
        let book = self.book.borrow();
        let here: HashSet<&str> =
            shapes.iter().flatten().flat_map(|s| s.iter().filter(|(p, _)| !p.ends_with('/')).map(|(_, v)| v.0.as_str())).collect();
        let bins: HashSet<String> = self
            .world
            .devices
            .iter()
            .flat_map(|d| d.files(&d.base.join("bin")).into_values().flatten())
            .map(|b| sync::book::label(&String::from_utf8_lossy(&b)).to_string())
            .collect();
        let kept: HashSet<String> = self.world.server.kept().into_iter().collect();
        for t in &book.made {
            let superseded = book.next.contains_key(t) || book.dead.contains(t);
            if !superseded && !here.contains(t.as_str()) && !kept.contains(t) && !bins.contains(t) {
                return Err(format!("{t} が、フォルダにも、サーバーの履歴にも、ゴミ箱にもない"));
            }
        }
        // 壊れた中身や、混ざった中身がない
        let made: HashSet<&str> = book.made.iter().map(String::as_str).chain(KEPT).chain([SECRET]).collect();
        if let Some(broken) = here.iter().find(|t| !made.contains(*t)) {
            let head: String = broken.chars().take(40).collect();
            return Err(format!("本人が作っていない中身がある（長さ {}）: {head:?}", broken.len()));
        }
        drop(book);
        // 2人目の「自分だけ」は、1人目に見えない
        let leaked = self.world.server.leaked();
        if leaked != 0 {
            return Err(format!("「自分だけ」のまとまりを、ほかの人の端末に渡した（{leaked}）"));
        }
        for device in self.world.devices.iter().filter(|d| PEOPLE[d.name] == 0) {
            if device.files(&device.base).values().flatten().any(|b| b.windows(SECRET.len()).any(|w| w == SECRET.as_bytes())) {
                return Err(format!("{}: ほかの人の「自分だけ」の中身がある", device.name));
            }
        }
        // 受け取って使われなかったものは、7日たったあとに開くと消える
        self.world.pass(8 * 24 * 60 * 60 * 1000);
        for d in 0..self.world.devices.len() {
            self.world.devices[d].restart();
            // 3. 何も残らない
            let device = &mut self.world.devices[d];
            for area in AREAS {
                for sub in ["new", "old"] {
                    let left = device.files(&device.folder(area).join(".eisdrive").join(sub));
                    if !left.is_empty() {
                        return Err(format!("{d}: {sub}/ に残った {:?}", left.keys()));
                    }
                }
            }
            let (pending, held) = (device.link().pending().unwrap(), device.link().held().unwrap());
            if pending != 0 || !held.is_empty() {
                return Err(format!("{d}: 未送信 {pending}、送れなかった分 {held:?}"));
            }
            let fetch = device.files(&device.data.join("fetch"));
            if !fetch.is_empty() {
                return Err(format!("{d}: fetch/ に残った {:?}", fetch.keys()));
            }
            device.close();
            let store = Store::open(&device.base.join("state")).map_err(|e| e.to_string())?;
            for area in AREAS {
                let open = store.space(area).journal().open().map_err(|e| e.to_string())?;
                if !open.is_empty() {
                    return Err(format!("{d}: 記録が残った {open:?}"));
                }
            }
            drop(store);
            // 4. サーバーの件と、端末の控えと、フォルダが合っている
            self.agrees(d)?;
            self.world.devices[d].open();
        }
        Ok(())
    }
    /// `d` の通信の部品を閉じている間に呼ぶ
    fn agrees(&self, d: usize) -> Result<(), String> {
        let device = &self.world.devices[d];
        let store = eiscloud_client::store::Store::open(&device.data).map_err(|e| e.0.as_str().to_string())?;
        for (area, group) in AREAS.into_iter().zip(&device.groups) {
            let server = self.world.server.items(group);
            let mut statement = store.raw.prepare("SELECT id, ver FROM items WHERE group_id = ?1 AND deleted = 0 ORDER BY id").unwrap();
            let rows = statement.query_map([group], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap();
            let client: Vec<(String, String)> = rows.map(Result::unwrap).collect();
            let versions: Vec<(String, String)> = server.iter().map(|(id, ver, _)| (id.clone(), ver.clone())).collect();
            if client != versions {
                return Err(format!("{d} {area:?}: サーバーの件と控えが違う\nサーバー {versions:?}\n控え {client:?}"));
            }
            let mut there: BTreeMap<String, usize> = BTreeMap::new();
            for (_, _, body) in &server {
                if let Some(body) = body {
                    *there.entry(body.clone()).or_default() += 1;
                }
            }
            let mut here: BTreeMap<String, usize> = BTreeMap::new();
            for (path, (body, _)) in device.shape(area) {
                if !path.ends_with('/') {
                    *here.entry(body).or_default() += 1;
                }
            }
            if here != there {
                return Err(format!("{d} {area:?}: サーバーの中身とフォルダが違う\nサーバー {there:?}\nフォルダ {here:?}"));
            }
        }
        Ok(())
    }
    /// 失敗したときの、最後の様子
    fn state(&self) -> String {
        let mut out = String::new();
        for d in &self.world.devices {
            let link = d.link.as_ref().map(|_| (d.link().pending().ok(), d.link().held().ok()));
            out += &format!("\n端末 {}: {link:?}", d.name);
            for area in AREAS {
                out += &format!("\n  {area:?} {:?}", d.shape(area));
            }
        }
        for (i, group) in
            [&self.world.devices[0].groups[0], &self.world.devices[2].groups[0], &self.world.devices[0].groups[1]].into_iter().enumerate()
        {
            out += &format!("\nサーバー {}: {:?}", ["1人目の自分だけ", "2人目の自分だけ", "家族"][i], self.world.server.items(group));
        }
        out
    }
}

fn number(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.parse().ok()
}

fn one(seed: u64) -> Result<(), String> {
    let log = Log::default();
    let keep = log.clone();
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let mut run = Run::new(seed, keep)?;
        let result = (0..2).try_for_each(|_| {
            run.chaos();
            run.check()
        });
        result.map_err(|e| {
            let state = if run.world.devices.iter().all(|d| d.link.is_some()) { run.state() } else { String::new() };
            format!("{e}{state}")
        })
    }))
    .unwrap_or_else(|_| Err("panic".to_string()));
    done.map_err(|e| format!("種 {seed}: {}\n{}\n種 {seed}: {e}", e.lines().next().unwrap_or_default(), log.text()))
}

#[test]
fn nothing_is_lost_over_the_real_link() {
    if let Some(seed) = number("LINK_SEED") {
        return one(seed).unwrap_or_else(|e| panic!("{e}"));
    }
    let (from, count) = (number("LINK_FROM").unwrap_or(0), number("LINK_SEEDS").unwrap_or(6));
    // 並列は2まで
    let half = |odd: u64| (from..from + count).filter(|s| s % 2 == odd).filter_map(|s| one(s).err()).take(3).collect::<Vec<_>>();
    let bad = std::thread::scope(|scope| {
        let other = scope.spawn(|| half(1));
        let mut bad = half(0);
        bad.extend(other.join().unwrap());
        bad
    });
    let failed: Vec<&str> = bad.iter().filter_map(|b| b.lines().next()).collect();
    if let Some(first) = bad.iter().min_by_key(|b| b.len()) {
        panic!("{failed:#?}\n{first}");
    }
}

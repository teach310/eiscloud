//! 同じ記録を使う3つの Cloud が、同じファイルを受け取り、途中でやめ、落ち、入れ直し、片づけるのを、
//! 読み書きと通信の1つずつの間に割り込ませる。渡した中身と、「ある」と記録した中身が、いつも本物と同じかを見る。
//! 種の数は OVERLAP=<数>、1つだけ見るのは OVERLAP_SEED=<種>

use std::cell::{Cell, RefCell};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use eiscloud_client::outside::{Incoming, Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted};
use eiscloud_client::protocol::Scope;
use eiscloud_client::store::Store;
use eiscloud_client::{Body, Cloud, Code, FileRef, NewFile, Options, Writer};

/// 一度に書く量（256KB）より大きくして、部分の途中でも書かせる
const PART: u64 = 300_000;
const FILES: [(&str, usize, &str); 3] = [
    ("552f87451d0a57bfcd5ddbddfd7fd5ca29b0e61a50e4ae67d8fc6119114f79be", 700_000, "1"),
    ("3d88ca104073e29d6563ec9191018cce6e9a0e22478dc71fd724df5af93b6dbb", 100_000, "2"),
    ("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", 0, "3"),
];
fn bytes(n: usize) -> Vec<u8> {
    (0..FILES[n].1).map(|i| ((i * 7 + i / 251 + n + 1) % 256) as u8).collect()
}
fn id(n: usize) -> String {
    FILES[n].2.repeat(32)
}
fn wanted(n: usize) -> FileRef {
    FileRef { id: id(n), size: FILES[n].1 as i64, hash: FILES[n].0.into(), missing: false }
}

/// 種から決まる乱数
#[derive(Clone)]
struct Dice(Rc<Cell<u64>>);
impl Dice {
    fn next(&self) -> u64 {
        let mut z = self.0.get().wrapping_add(0x9e37_79b9_7f4a_7c15);
        self.0.set(z);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// 一度ゆずる
struct Step(bool);
impl Future for Step {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if std::mem::replace(&mut self.0, true) { Poll::Ready(()) } else { Poll::Pending }
    }
}
struct Work {
    cloud: usize,
    run: Box<dyn FnOnce() + Send>,
    done: Rc<Cell<bool>>,
}
struct Done(Rc<Cell<bool>>);
impl Future for Done {
    type Output = ();
    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if self.0.get() { Poll::Ready(()) } else { Poll::Pending }
    }
}
#[derive(Clone)]
struct Side {
    cloud: usize,
    dice: Dice,
    works: Rc<RefCell<Vec<Work>>>,
    /// 続きから受け取った回数
    resumed: Rc<Cell<usize>>,
}
impl Outside for Side {
    fn now(&self) -> i64 {
        1_900_000_000_000
    }
    fn random(&self, out: &mut [u8]) {
        out.fill_with(|| self.dice.next() as u8);
    }
    fn sleep(&self, _: u64) -> Later<'_, ()> {
        Box::pin(Step(false))
    }
    /// 頼んだ人が待つのをやめても、いつか動く
    fn offload(&self, run: Box<dyn FnOnce() + Send>) -> Later<'_, ()> {
        let done = Rc::new(Cell::new(false));
        self.works.borrow_mut().push(Work { cloud: self.cloud, run, done: done.clone() });
        Box::pin(Done(done))
    }
}
struct Coming {
    left: Vec<u8>,
    dice: Dice,
}
impl Incoming for Coming {
    fn next(&mut self) -> Later<'_, Result<Option<Vec<u8>>, Offline>> {
        Box::pin(async {
            Step(false).await;
            let most = (1 + self.dice.below(400_000)).min(self.left.len());
            let rest = self.left.split_off(most);
            let now = std::mem::replace(&mut self.left, rest);
            Ok(if now.is_empty() { None } else { Some(now) })
        })
    }
}
impl Net for Side {
    fn call<'a>(&'a self, path: &'a str, _: Option<&'a str>, _: String) -> Later<'a, Result<Reply, Offline>> {
        let [p, d, k, s, v] = ["a", "b", "c", "d", "e"].map(|c| c.repeat(32));
        let body = format!(r#"{{"person":"{p}","device":"{d}","key":"{k}","secret":"{s}","server":"{v}"}}"#);
        let reply = if path == "/v1/register" { Ok(Reply { status: 200, body, server: None }) } else { Err(Offline) };
        Box::pin(async move { reply })
    }
    fn send<'a>(&'a self, _: &'a str, _: PartInfo<'a>, _: Body, _: &'a dyn Fn(u64)) -> Later<'a, Result<Reply, Offline>> {
        Box::pin(async { Err(Offline) })
    }
    fn receive<'a>(&'a self, _: &'a str, file: Wanted<'a>, from: u64) -> Later<'a, Result<Received, Offline>> {
        Box::pin(async move {
            Step(false).await;
            if from > 0 {
                self.resumed.set(self.resumed.get() + 1);
            }
            let n = (0..FILES.len()).find(|n| id(*n) == file.id).expect("知っているファイル");
            let left = bytes(n).split_off(usize::try_from(from).expect("位置"));
            Ok(Received { status: 200, body: Some(Box::new(Coming { left, dice: self.dice.clone() })) })
        })
    }
}

type Slot = Rc<RefCell<Option<Rc<Cloud>>>>;
struct Task {
    cloud: usize,
    work: Pin<Box<dyn Future<Output = ()>>>,
}
struct Play {
    seed: u64,
    dir: PathBuf,
    dice: Dice,
    works: Rc<RefCell<Vec<Work>>>,
    resumed: Rc<Cell<usize>>,
    slots: Vec<Slot>,
    tasks: Vec<Task>,
    group: String,
    helds: usize,
    /// 持っている間は、指定した場所に受け取っている
    saving: [Rc<()>; 3],
}
impl Play {
    fn side(&self, cloud: usize) -> Side {
        Side { cloud, dice: self.dice.clone(), works: self.works.clone(), resumed: self.resumed.clone() }
    }
    fn open(&mut self, cloud: usize) {
        let (side, slot) = (self.side(cloud), self.slots[cloud].clone());
        // 1つだけは、2つ目のファイルが入ると、はじめのを捨てる
        let keep_bytes = (cloud == 2).then_some(750_000);
        let store = Rc::new(Store::open(&self.dir).expect("開く"));
        let work = Box::pin(async move {
            let options = Options { merge_ms: 0, keep_bytes, part_bytes: PART, keep_files: cloud != 1 };
            let opened = Cloud::open(store, Rc::new(side.clone()), Rc::new(side), options).await.expect("開く");
            *slot.borrow_mut() = Some(Rc::new(opened));
        });
        self.tasks.push(Task { cloud, work });
    }
    /// 1つだけ進める。進めるものがなければ false
    fn turn(&mut self) -> bool {
        let (tasks, works) = (self.tasks.len(), self.works.borrow().len());
        if tasks + works == 0 {
            return false;
        }
        let n = self.dice.below(tasks + works);
        if n >= tasks {
            let work = self.works.borrow_mut().remove(n - tasks);
            (work.run)();
            work.done.set(true);
        } else if self.tasks[n].work.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready() {
            drop(self.tasks.remove(n));
        }
        true
    }
    fn drain(&mut self) {
        for _ in 0..1_000_000 {
            if !self.turn() {
                return;
            }
        }
        panic!("種 {}：終わらない", self.seed);
    }
    /// アプリが落ちる。頼んであった読み書きも、始まっていなければ、されない
    fn crash(&mut self, cloud: usize) {
        self.tasks.retain(|t| t.cloud != cloud);
        self.works.borrow_mut().retain(|w| w.cloud != cloud);
        self.slots[cloud].borrow_mut().take();
    }
    fn sql(&self, sql: &str) {
        Store::open(&self.dir).expect("開く").raw.execute_batch(sql).expect("SQL");
    }
    fn receive(&mut self, cloud: usize, it: Rc<Cloud>, n: usize) {
        let (seed, group) = (self.seed, self.group.clone());
        let work = Box::pin(async move {
            let mut got = Vec::new();
            let mut body = it.open_file(&group, &id(n), Some(&wanted(n)), None).await.expect("開ける");
            // 渡したあとに、変わってもいけない
            for _ in 0..20 {
                Step(false).await;
            }
            body.read_to_end(&mut got).expect("読む");
            assert!(got == bytes(n), "種 {seed}：渡した中身が違う");
        });
        self.tasks.push(Task { cloud, work });
    }
    /// この Cloud だけを、until になるか、することがなくなるまで進める
    fn only(&mut self, cloud: usize, until: impl Fn(&Play) -> bool) {
        while !until(self) {
            let work = self.works.borrow().iter().position(|w| w.cloud == cloud);
            if let Some(n) = work {
                let work = self.works.borrow_mut().remove(n);
                (work.run)();
                work.done.set(true);
            } else if let Some(n) = self.tasks.iter().position(|t| t.cloud == cloud) {
                if self.tasks[n].work.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready() {
                    drop(self.tasks.remove(n));
                }
            } else {
                return;
            }
        }
    }
    fn count(&self, sql: &str) -> i64 {
        Store::open(&self.dir).expect("開く").raw.query_row(sql, [], |r| r.get(0)).expect("SQL")
    }
    fn act(&mut self) {
        let cloud = self.dice.below(3);
        let Some(it) = self.slots[cloud].borrow().clone() else { return };
        let (seed, group) = (self.seed, self.group.clone());
        match self.dice.below(20) {
            0..=4 => {
                let n = [0, 0, 0, 1, 2][self.dice.below(5)];
                self.receive(cloud, it, n);
            }
            // 待つのをやめる。開いている途中のものは、やめない
            5..=7 => {
                let all: Vec<usize> = (0..self.tasks.len()).filter(|n| self.slots[self.tasks[*n].cloud].borrow().is_some()).collect();
                if !all.is_empty() {
                    drop(self.tasks.remove(all[self.dice.below(all.len())]));
                }
            }
            8 => {
                drop(it);
                self.crash(cloud);
                self.open(cloud);
            }
            // 置き場を空けるために捨てたのと同じ
            9..=11 => self.sql(&format!("DELETE FROM files WHERE id = '{}' AND state IN ('here', 'getting')", id(0))),
            // サーバーに、前に送りかけたものと中身が違うと言われたときと同じ
            12 | 13 => self.sql("DELETE FROM hashes WHERE body IN (SELECT body FROM files WHERE state IN ('here', 'unsent'))"),
            // 置いてあるファイルを、写しを作らずに渡す
            14 | 15 => {
                let name = format!("n{}", self.helds);
                self.helds += 1;
                let work = Box::pin(async move {
                    let path = it.staging().await.expect("作る").join(name);
                    std::fs::write(&path, bytes(1)).expect("書く");
                    let added = it.add_placed(&group, &path).await.expect("渡す");
                    assert!((added.size, added.hash.as_str()) == (100_000, FILES[1].0) && !path.exists(), "種 {seed}");
                    let put = |w: &mut Writer<'_>| w.put(&group, &added.id, "1", std::slice::from_ref(&added.id));
                    it.write(put).await.expect("書く");
                });
                self.tasks.push(Task { cloud, work });
            }
            // 指定した場所に受け取る
            16 | 17 => {
                let to = self.dir.join(format!("to{cloud}"));
                // 同時に2回は頼まない。やめたあとなら、前の読み書きがまだ残っていることはある
                if Rc::strong_count(&self.saving[cloud]) > 1 {
                    return;
                }
                let one = self.saving[cloud].clone();
                let work = Box::pin(async move {
                    let _one = one;
                    match it.save_file(&group, &id(0), Some(&wanted(0)), &to, None).await {
                        Ok(added) => {
                            assert!(
                                added.hash == FILES[0].0 && std::fs::read(&to).expect("読む") == bytes(0),
                                "種 {seed}：渡した中身が違う"
                            );
                            std::fs::remove_file(&to).expect("消す");
                        }
                        // 前の受け取りが、まだ書いている
                        Err(e) if e.0 == Code::Busy => {}
                        // 前の受け取りが、名前を付けたあとでやめた
                        Err(e) => {
                            assert!(e.0 == Code::Invalid && std::fs::read(&to).expect("読む") == bytes(0), "種 {seed}：{e}");
                            std::fs::remove_file(&to).expect("消す");
                        }
                    }
                });
                self.tasks.push(Task { cloud, work });
            }
            // 「送れなかった分」にして、新しいまとまりに入れ直す
            _ => {
                let key = format!("h{}", self.helds);
                self.helds += 1;
                self.sql(&format!(
                    "INSERT INTO held VALUES ('{key}', 'put', 'notes', '{group}', 'i', '1', 'private', 'scope_changed', 1);
                     INSERT INTO held_files VALUES ('{key}', 0, '{}')",
                    id(0)
                ));
                let work = Box::pin(async move {
                    Step(false).await;
                    it.save_held_as_new_with(&key, |data: &str, _: &[NewFile]| data.to_string()).await.expect("入れ直す");
                });
                self.tasks.push(Task { cloud, work });
            }
        }
    }
    /// 「ある」と記録したものが、本物と同じか
    fn check(&self) {
        let store = Store::open(&self.dir).expect("開く");
        let mut all = store.raw.prepare("SELECT body, size, state FROM files WHERE state IN ('here', 'unsent')").expect("SQL");
        let rows = all.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize, r.get::<_, String>(2)?))).expect("SQL");
        for row in rows {
            let (body, size, state) = row.expect("行");
            let n = (0..FILES.len()).find(|n| FILES[*n].1 == size).expect("大きさ");
            let there = std::fs::read(self.dir.join("bodies").join(&body));
            assert!(
                there.as_ref().is_ok_and(|b| *b == bytes(n)),
                "種 {}：{state} なのに、中身が{}",
                self.seed,
                if there.is_ok() { "違う" } else { "ない" }
            );
        }
    }
}

/// 登録してまとまりを1つ作り、3つとも開いたところまで
fn begin(root: &Path, seed: u64) -> Play {
    let mut p = Play {
        seed,
        dir: root.join(seed.to_string()),
        dice: Dice(Rc::new(Cell::new(seed))),
        works: Rc::default(),
        resumed: Rc::default(),
        slots: (0..3).map(|_| Slot::default()).collect(),
        tasks: Vec::new(),
        group: String::new(),
        helds: 0,
        saving: Default::default(),
    };
    p.open(0);
    p.drain();
    let (first, group) = (p.slots[0].borrow().clone().expect("開いた"), Rc::new(RefCell::new(String::new())));
    let made = group.clone();
    let work = Box::pin(async move {
        first.register("x", "x").await.expect("登録");
        *made.borrow_mut() = first.write(|w| w.create_group("notes", Scope::Private)).await.expect("作る");
    });
    p.tasks.push(Task { cloud: 0, work });
    p.drain();
    p.group = group.borrow().clone();
    p.open(1);
    p.open(2);
    p.drain();
    p
}
fn play(root: &Path, seed: u64) -> usize {
    let mut p = begin(root, seed);
    for _ in 0..30 {
        p.act();
        for _ in 0..p.dice.below(60) {
            p.turn();
        }
        p.check();
    }
    p.drain();
    p.check();
    // 開き直せば、どの記録も指していない中身は残らない
    (0..3).for_each(|n| p.crash(n));
    p.open(0);
    p.drain();
    p.check();
    let store = Store::open(&p.dir).expect("開く");
    let used: i64 =
        store.raw.query_row("SELECT count(DISTINCT body) FROM files WHERE state IN ('here', 'unsent')", [], |r| r.get(0)).expect("SQL");
    let getting: i64 =
        store.raw.query_row("SELECT count(*) FROM files WHERE state IN ('getting', 'adding')", [], |r| r.get(0)).expect("SQL");
    let there = std::fs::read_dir(p.dir.join("bodies")).map_or(0, |d| d.count() as i64);
    assert!((used..=used + getting).contains(&there), "種 {seed}：中身が {there} 個、記録が {used} 個と途中のもの {getting} 個");
    p.resumed.get()
}

const MEMORY: &str = "/dev/shm";
/// 失敗しても片づける
struct Clean(PathBuf);
impl Drop for Clean {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn root(name: &str) -> (PathBuf, Clean) {
    let base = if Path::new(MEMORY).exists() { MEMORY.into() } else { std::env::temp_dir() };
    let root = base.join(format!("eiscloud-overlap-{name}-{}", std::process::id()));
    std::fs::create_dir(&root).expect("作る");
    (root.clone(), Clean(root))
}

/// 続きから受け取れると見てから、書く役を取るまでの間に、別の Cloud が受け取り終えていた。
/// 部分の記録がもうなくても、そろった中身を切り詰めない
#[test]
fn a_finished_file_is_not_resumed() {
    let (root, _clean) = root("finished");
    let mut p = begin(&root, 1);
    let cloud = |p: &Play, n: usize| p.slots[n].borrow().clone().expect("開いている");
    p.receive(0, cloud(&p, 0), 0);
    p.only(0, |p| p.count("SELECT count(*) FROM hashes") > 0);
    p.receive(1, cloud(&p, 1), 0);
    p.only(1, |p| p.works.borrow().iter().any(|w| w.cloud == 1));
    p.only(0, |_| false);
    assert_eq!(p.count("SELECT count(*) FROM files WHERE state = 'here'"), 1);
    p.sql("DELETE FROM hashes");
    // 途中でやめたり落ちたりしても、いつもそろっている
    p.only(1, |p| {
        p.check();
        false
    });
    assert_eq!(p.resumed.get(), 0);
}

#[test]
fn overlapping_clouds_never_mix_or_lose_contents() {
    let (root, _clean) = root("many");
    // ディスクへ書き切るのが遅い所では、少なくする
    let usual = if root.starts_with(MEMORY) { 300 } else { 60 };
    let number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let seeds = number("OVERLAP_SEED").map_or(0..number("OVERLAP").unwrap_or(usual), |one| one..one + 1);
    let one = seeds.end - seeds.start == 1;
    let mut resumed = 0;
    for seed in seeds {
        resumed += play(&root, seed);
        std::fs::remove_dir_all(root.join(seed.to_string())).expect("片づける");
    }
    assert!(one || resumed > 0, "続きから受け取った回がない");
    println!("続きから {resumed} 回");
}

//! 乱数で、何台かの端末、本人の操作、途中で落ちること、書いている最中の割り込みを混ぜる。
//!
//! `SYNC_SEEDS=2000 cargo test -p eisdrive-sync --release --test random` で長く回せる。`SYNC_SEED=<種>` で、1つだけ回す。
//! フォルダのオフとオンを混ぜる試験も、同じ数だけ回る。
//! 本物の時刻と番号を使うので、同じ種でも、まったく同じにはならないことがある。失敗は、操作の記録を出す。
//!
//! 荒らしている間、時計はときどきしか進めない（「控えた直前の2秒以内に変わったものは読む」の決まりを、素通りしないように）。

mod common;

use common::book::{Book, KEEP};
use common::*;
use eisdrive::gate::{Answer, Limits};
use eisdrive::node::Kind;
use eisdrive::off::Outside;
use eisdrive::state::{Server, There};
use eisdrive::tree::LOST;
use eisdrive::{Hash, Id};
use eisdrive_disk::write::Journal;
use eisdrive_store::{Area, Store};
use eisdrive_sync::State;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

const AREAS: [Area; 2] = [Area::Mine, Area::Family];

/// サーバーの姿で生きているフォルダ（断られる「戻したもの」は除く）
fn folders(server: &Server) -> Vec<Id> {
    let live = server.iter().filter(|(id, t)| *id != LOST && There::as_live(t).is_some_and(|l| l.node.kind == Kind::Dir));
    live.map(|(id, _)| id.clone()).collect()
}

fn index(area: Area) -> usize {
    AREAS.iter().position(|&a| a == area).unwrap()
}

struct Run {
    world: World,
    book: Rc<RefCell<Book>>,
    rng: Rng,
    steps: usize,
    /// フォルダのオフとオンを混ぜる
    toggles: bool,
}

impl Run {
    fn new(seed: u64) -> Run {
        let mut rng = Rng(seed);
        let count = 2 + usize::from(rng.one_in(3));
        let areas = if rng.one_in(2) { &AREAS[..] } else { &AREAS[..1] };
        let limits = if rng.one_in(3) { Limits { files: 2, few: 1, ..Limits::default() } } else { Limits::default() };
        let mut world = World::with(count, areas, limits);
        let book = Book { rng: Rng(seed ^ 0x5eed), ..Book::default() };
        for &area in areas {
            world.devices[0].write(area, KEEP, "keep");
        }
        world.settle();
        let steps = number("SYNC_STEPS").unwrap_or(60) as usize;
        Run { world, book: Rc::new(RefCell::new(book)), rng, steps, toggles: false }
    }
    fn roots(&self, d: usize) -> Vec<PathBuf> {
        let device = &self.world.devices[d];
        device.areas.iter().map(|&a| device.folder(a)).collect()
    }
    fn log(&self, text: String) {
        self.book.borrow_mut().log.push(text);
    }
    fn chaos(&mut self) {
        for d in 0..self.world.devices.len() {
            let (book, roots) = (self.book.clone(), self.roots(d));
            self.world.devices[d].control.borrow_mut().meddle = Some(Box::new(move |call, path| {
                if let Some(path) = path {
                    book.borrow_mut().meddle(d, call, &roots, path);
                }
            }));
        }
        for _ in 0..self.rng.below(self.steps) + 5 {
            if self.toggles && self.rng.one_in(6) {
                self.toggle();
            }
            let d = self.rng.below(self.world.devices.len());
            match self.rng.below(12) {
                0..=4 => {
                    let roots = self.roots(d);
                    self.book.borrow_mut().user(d, &roots);
                }
                5 => {
                    let lost = if self.rng.one_in(3) { Some(self.rng.below(4)) } else { None };
                    self.log(format!("{d}: 同期 {lost:?}"));
                    let device = &self.world.devices[d];
                    let mut clouds = device.cloud.borrow_mut();
                    for (net, cloud) in device.nets.borrow_mut().iter_mut().zip(clouds.iter_mut()) {
                        net.sync(cloud, lost);
                    }
                }
                6 => {
                    let device = &self.world.devices[d];
                    let question = device.screen.borrow().shown.first().map(|q| q.no);
                    if let Some(no) = question {
                        let answer = if self.rng.one_in(2) { Answer::Allow } else { Answer::Restore };
                        device.screen.borrow_mut().answers.push((no, answer));
                        self.log(format!("{d}: 答える {answer:?}"));
                    }
                    if self.rng.one_in(3) {
                        device.nets.borrow_mut()[self.rng.below(2)].busy = 1 + self.rng.below(3);
                        self.log(format!("{d}: 取るのに時間がかかる"));
                    }
                }
                7 => {
                    if self.rng.one_in(6) {
                        // フォルダが古い時点に戻った
                        let device = &self.world.devices[d];
                        let id = device.folder(Area::Mine).join(".eisdrive/id");
                        let mark = fs::read_to_string(&id).unwrap();
                        let (terminal, count) = mark.trim().split_once(' ').unwrap();
                        fs::write(&id, format!("{terminal} {}\n", count.parse::<u64>().unwrap() + 3)).unwrap();
                        self.log(format!("{d}: 控えが古くなる"));
                    }
                    let past = self.rng.below(40_000) as i64;
                    self.world.offset += past;
                    self.log(format!("時間 {past}"));
                }
                _ => {
                    let now = self.world.now();
                    let crash = self.rng.one_in(4).then(|| (1 + self.rng.below(60) as u64, self.rng.one_in(2)));
                    if let Some((n, after)) = crash {
                        let mut control = self.world.devices[d].control.borrow_mut();
                        control.crash = Some((control.calls + n, after));
                    }
                    match self.world.devices[d].look(now) {
                        Some(report) => {
                            self.world.devices[d].control.borrow_mut().crash = None;
                            self.log(format!("{d}: 見直し {} {:?} {:?}", report.done, report.folders, report.notes));
                        }
                        None => self.log(format!("{d}: 落ちた {crash:?}")),
                    }
                }
            }
        }
        for device in &self.world.devices {
            let mut control = device.control.borrow_mut();
            (control.meddle, control.crash) = (None, None);
        }
    }
    /// オフにするフォルダがないと試せないので、はじめに中身のあるフォルダを置く
    fn plant(&mut self) {
        let areas = self.world.devices[0].areas.clone();
        for area in areas {
            for path in ["c/a.txt", "c/写真/b.txt", "写真/a.txt"] {
                let token = self.book.borrow_mut().token();
                self.world.devices[0].write(area, path, &token);
            }
        }
        self.world.settle();
    }
    /// サーバーのフォルダを1つ選んで、オフとオンを切り替える
    fn toggle(&mut self) {
        let d = self.rng.below(self.world.devices.len());
        let device = &mut self.world.devices[d];
        let Some(&area) = self.rng.pick(&device.areas) else { return };
        let dirs = folders(&device.nets.borrow()[index(area)].server());
        let Some(id) = self.rng.pick(&dirs) else { return };
        let off = device.engine().off(area).unwrap();
        if off.contains_key(id) {
            device.engine().turn_on(area, id).unwrap();
        } else if device.engine().turn_off(area, id).is_err() {
            return;
        }
        let what = if off.contains_key(id) { "オン" } else { "オフ" };
        self.log(format!("{d}: {what} {}", &id[..4]));
    }
    /// 端末の控えで、オフで外れるはずなのに残っているもの
    fn left_outside(&mut self, d: usize) -> Result<Vec<String>, String> {
        let device = &mut self.world.devices[d];
        let mut offs = Vec::new();
        for &area in &device.areas.clone() {
            offs.push((area, device.engine().off(area).map_err(|e| e.to_string())?));
        }
        device.engine = None;
        let store = Store::open(&device.base.join("state")).map_err(|e| e.to_string())?;
        let mut left = Vec::new();
        for (area, off) in offs {
            let server = device.nets.borrow()[index(area)].server();
            let rows = store.space(area).rows().map_err(|e| e.to_string())?;
            let outside = Outside::of(&server, &rows, &off);
            left.extend(rows.iter().filter(|(id, _)| outside.has(id)).map(|(_, r)| r.spot.name.clone()));
        }
        drop(store);
        device.open();
        Ok(left)
    }
    /// ディスクの上の中身の全部（`.eisdrive` は除く）
    fn held(&self) -> HashSet<String> {
        let devices = self.world.devices.iter();
        devices.flat_map(|d| d.areas.iter().flat_map(|&a| d.shape(a).into_values())).filter(|t| !t.is_empty()).collect()
    }
    /// オフのまま落ち着かせて見てから、全部をオンに戻す
    fn all_on(&mut self) -> Result<(), String> {
        self.log("オフのまま、そろえる".into());
        self.world.offset += 3_700_000;
        let held = self.held();
        self.world.try_settle()?;
        for d in 0..self.world.devices.len() {
            let left = self.left_outside(d)?;
            if !left.is_empty() {
                return Err(format!("{d}: 落ち着いても、オフのものが残る {left:?}"));
            }
        }
        let now = self.held();
        for t in held {
            let sent = self.world.cloud.borrow().iter().any(|c| c.history.contains(&hash(t.as_bytes())));
            if !sent && !now.contains(&t) {
                return Err(format!("オフのあいだに、{} がなくなった", common::book::label(&t)));
            }
        }
        for device in &mut self.world.devices {
            for area in device.areas.clone() {
                for id in device.engine().off(area).map_err(|e| e.to_string())?.into_keys() {
                    device.engine().turn_on(area, &id).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    }
    /// 誰も何もしていないときに、全部のフォルダをオフにして、戻す。サーバーは何も変わらず、端末は元どおりになる
    fn off_and_back(&mut self) -> Result<(), String> {
        let cloud = |world: &World| {
            let clouds = world.cloud.borrow();
            let items = clouds.iter().flat_map(|c| c.items.iter().map(|(id, v)| (id.clone(), v.as_ref().map(|v| v.uid))));
            items.collect::<Vec<_>>()
        };
        let shapes = |world: &World| world.devices.iter().map(|d| d.areas.iter().map(|&a| d.shape(a)).collect()).collect::<Vec<Vec<_>>>();
        let (before, shape) = (cloud(&self.world), shapes(&self.world));
        self.log("全部オフ".into());
        for device in &mut self.world.devices {
            for area in device.areas.clone() {
                let dirs = folders(&device.nets.borrow()[index(area)].server());
                for id in dirs {
                    device.engine().turn_off(area, &id).map_err(|e| e.to_string())?;
                }
            }
        }
        // 途中で落ちる
        for _ in 0..self.rng.below(6) {
            let d = self.rng.below(self.world.devices.len());
            let (n, after) = (1 + self.rng.below(60) as u64, self.rng.one_in(2));
            let mut control = self.world.devices[d].control.borrow_mut();
            control.crash = Some((control.calls + n, after));
            drop(control);
            let now = self.world.now();
            let crashed = self.world.devices[d].look(now).is_none();
            self.world.devices[d].control.borrow_mut().crash = None;
            self.log(format!("{d}: 見直し（落ちた {crashed}）"));
        }
        self.world.try_settle()?;
        for d in 0..self.world.devices.len() {
            let left = self.left_outside(d)?;
            if !left.is_empty() {
                return Err(format!("{d}: 全部オフなのに残る {left:?}"));
            }
            let report = self.world.round(d);
            if report.folders.iter().any(|(_, s)| *s != State::Running) {
                return Err(format!("{d}: 全部オフで止まる {:?}", report.folders));
            }
        }
        if cloud(&self.world) != before {
            return Err("オフにしたら、サーバーが変わった".into());
        }
        self.all_on()?;
        self.world.try_settle()?;
        if cloud(&self.world) != before {
            return Err("オンに戻したら、サーバーが変わった".into());
        }
        if shapes(&self.world) != shape {
            return Err(format!("元に戻らない\n{shape:?}\n{:?}", shapes(&self.world)));
        }
        Ok(())
    }
    fn check(&mut self) -> Result<(), String> {
        self.log("そろえる".into());
        // 失敗した動きの、次に試すまでの間を過ぎてから
        self.world.offset += 3_700_000;
        self.world.try_settle()?;
        let shapes = |d: &Device| d.areas.iter().map(|&a| d.shape(a)).collect::<Vec<_>>();
        let first = shapes(&self.world.devices[0]);
        for (i, d) in self.world.devices.iter().enumerate().skip(1) {
            if shapes(d) != first {
                return Err(format!("0 と {i} の形が違う\n{first:?}\n{:?}", shapes(d)));
            }
        }
        let book = self.book.borrow();
        let here: HashSet<&String> = first.iter().flat_map(|s| s.values()).collect();
        let bins: HashSet<String> = self
            .world
            .devices
            .iter()
            .flat_map(|d| d.files("bin").into_values().flatten())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .collect();
        let buried: HashSet<Hash> = self.world.cloud.borrow().iter().flat_map(|c| c.buried.iter().copied()).collect();
        // オフで外した中身は、それを見ていない端末の直しが勝つと、履歴にだけ残る（docs/eisdrive.md の「弱点」）。
        // そのあと件が消されても同じ。オフを混ぜるときだけ、外した中身のうち、その件の履歴にあって、
        // 件がサーバーで生きているか、見ていない直しが上に乗った版が消された（`buried`）ものを、残っていると数える
        // （`drive/tests/random.rs` と同じ）
        let aside: Vec<(usize, Id, Hash)> = self.world.devices.iter().flat_map(|d| d.control.borrow().aside.clone()).collect();
        let kept = |t: &String| {
            let h = hash(t.as_bytes());
            let clouds = self.world.cloud.borrow();
            self.toggles
                && aside.iter().filter(|a| a.2 == h).any(|(area, id, _)| {
                    let cloud = &clouds[*area];
                    let there = cloud.items.get(id).is_some_and(Option::is_some) || cloud.buried.contains(&h);
                    there && cloud.versions.get(id).is_some_and(|v| v.contains(&h))
                })
        };
        for t in &book.made {
            let after = book.after(t);
            let gone = after.iter().any(|t| bins.contains(t) && buried.contains(&hash(t.as_bytes())));
            if !after.iter().any(|t| here.contains(t) || book.dead.contains(t) || kept(t)) && !gone {
                let history = self.world.cloud.borrow().iter().any(|c| c.history.contains(&hash(t.as_bytes())));
                return Err(format!("{t} も、それを直したものも、フォルダにない（ゴミ箱 {}、履歴 {history}）", bins.contains(t)));
            }
        }
        drop(book);
        for (i, d) in self.world.devices.iter_mut().enumerate() {
            for &area in &d.areas {
                let dir = format!("{}/.eisdrive", folder_name(area));
                for sub in ["new", "old"] {
                    let left = d.files(&format!("{dir}/{sub}"));
                    if !left.is_empty() {
                        return Err(format!("{i}: {sub}/ に残った {:?}", left.keys()));
                    }
                }
            }
            d.engine = None;
            let store = Store::open(&d.base.join("state")).map_err(|e| e.to_string())?;
            for &area in &d.areas {
                let open = store.space(area).journal().open().map_err(|e| e.to_string())?;
                if !open.is_empty() {
                    return Err(format!("{i}: 記録が残った {open:?}"));
                }
            }
            drop(store);
            d.open();
        }
        Ok(())
    }
}

fn number(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.parse().ok()
}

fn one(seed: u64, toggles: bool) -> Result<(), String> {
    let log: Rc<RefCell<Option<Rc<RefCell<Book>>>>> = Rc::default();
    let keep = log.clone();
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let mut run = Run::new(seed);
        run.toggles = toggles;
        *keep.borrow_mut() = Some(run.book.clone());
        if toggles {
            run.plant();
        }
        for _ in 0..2 {
            run.chaos();
            if toggles {
                run.all_on()?;
            }
            run.check()?;
        }
        if toggles {
            run.off_and_back()?;
        }
        Ok(())
    }))
    .unwrap_or_else(|_| Err("panic".to_string()));
    done.map_err(|e| {
        let lines = log.borrow().as_ref().map(|b| b.borrow().log.join("\n")).unwrap_or_default();
        format!("種 {seed}: {e}\n{lines}")
    })
}

#[test]
fn nothing_is_lost_and_all_agree() {
    seeds(false);
}

#[test]
fn nothing_is_lost_with_folders_off_and_on() {
    seeds(true);
}

fn seeds(toggles: bool) {
    if let Some(seed) = number("SYNC_SEED") {
        return one(seed, toggles).unwrap_or_else(|e| panic!("{e}"));
    }
    let (from, count) = (number("SYNC_FROM").unwrap_or(0), number("SYNC_SEEDS").unwrap_or(20));
    // 並列は2まで
    let half = |odd: u64| (from..from + count).filter(|s| s % 2 == odd).filter_map(|s| one(s, toggles).err()).take(5).collect::<Vec<_>>();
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

//! 乱数で、何台かの端末、本人の操作、途中で落ちること、書いている最中の割り込みを混ぜる。
//!
//! `SYNC_SEEDS=2000 cargo test -p eisdrive-sync --release --test random` で長く回せる。`SYNC_SEED=<種>` で、1つだけ回す。
//! 本物の時刻と番号を使うので、同じ種でも、まったく同じにはならないことがある。失敗は、操作の記録を出す。
//!
//! 荒らしている間、時計はときどきしか進めない（「控えた直前の2秒以内に変わったものは読む」の決まりを、素通りしないように）。

mod common;

use common::*;
use eisdrive::Hash;
use eisdrive::gate::{Answer, Limits};
use eisdrive_disk::write::Journal;
use eisdrive_store::{Area, Store};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const NAMES: &[&str] = &["a.txt", "A.txt", "b.txt", "か\u{3099}.txt", "が.txt", "c", "d:e", "CON", "写真", "写真 (2)"];
/// 全部消すとフォルダが止まるので、本人が触らないファイルを1つ置く
const KEEP: &str = "keep";
const AREAS: [Area; 2] = [Area::Mine, Area::Family];

/// 本人がしたこと
struct Book {
    rng: Rng,
    last: u64,
    /// 本人が作った中身の全部
    made: Vec<String>,
    /// 直したあとの中身
    next: HashMap<String, Vec<String>>,
    /// 本人が消した中身
    dead: HashSet<String>,
    log: Vec<String>,
}

/// `.eisdrive` と `KEEP` を除いた、道と、フォルダか
fn entries(root: &Path) -> Vec<(PathBuf, bool)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, bool)>) {
        let mut found: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
        found.sort_by_key(|e| e.file_name());
        for entry in found {
            let name = entry.file_name();
            if name == ".eisdrive" || name == KEEP {
                continue;
            }
            let dir = entry.file_type().is_ok_and(|t| t.is_dir());
            out.push((entry.path(), dir));
            if dir {
                walk(&entry.path(), out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

impl Book {
    fn token(&mut self) -> String {
        self.last += 1;
        let text = format!("t{:08}", self.last);
        self.made.push(text.clone());
        text
    }
    fn edited(&mut self, path: &Path, to: &str) {
        if let Ok(was) = fs::read_to_string(path) {
            self.next.entry(was).or_default().push(to.into());
        }
    }
    fn removed(&mut self, path: &Path) {
        if path.is_dir() {
            for (path, _) in entries(path) {
                self.removed_file(&path);
            }
        } else {
            self.removed_file(path);
        }
    }
    fn removed_file(&mut self, path: &Path) {
        if let Ok(text) = fs::read_to_string(path) {
            self.dead.insert(text);
        }
    }
    /// ファイルを直す。書き方は、そのまま、時刻を変えずに、別名で書いて置き換える
    fn edit(&mut self, path: &Path) -> &'static str {
        let new = self.token();
        self.edited(path, &new);
        let changed = |path: &Path| fs::metadata(path).map(|m| (m.ctime(), m.ctime_nsec() / 1_000_000)).unwrap();
        let before = changed(path);
        let how = match self.rng.below(3) {
            0 => {
                fs::write(path, new).unwrap();
                "直す"
            }
            1 => {
                let mtime = fs::metadata(path).unwrap().modified().unwrap();
                let mut file = fs::OpenOptions::new().write(true).truncate(true).open(path).unwrap();
                file.write_all(new.as_bytes()).unwrap();
                file.set_modified(mtime).unwrap();
                "時刻を変えずに直す"
            }
            _ => {
                let temp = path.parent().unwrap().join(".swap");
                fs::write(&temp, new).unwrap();
                fs::rename(temp, path).unwrap();
                "別名で書いて置き換える"
            }
        };
        // 見直しの時計は先に進めてあるので、「控えた直前に変わったものは読む」が効かない。
        // ふつうの時計では起きない、同じミリ秒のうちの同じ大きさの書き直し（姿が変わらない）にしない
        while changed(path) == before {
            std::thread::sleep(std::time::Duration::from_millis(1));
            fs::set_permissions(path, fs::metadata(path).unwrap().permissions()).unwrap();
        }
        how
    }
    /// 本人の操作を1つ。`roots` は、この端末のそろえるフォルダ
    fn user(&mut self, d: usize, roots: &[PathBuf]) {
        let root = roots[self.rng.below(roots.len())].clone();
        let all = entries(&root);
        let files: Vec<PathBuf> = all.iter().filter(|e| !e.1).map(|e| e.0.clone()).collect();
        let mut dirs: Vec<PathBuf> = all.iter().filter(|e| e.1).map(|e| e.0.clone()).collect();
        dirs.push(root.clone());
        let to = self.rng.pick(&dirs).unwrap().join(self.rng.pick(NAMES).unwrap());
        let free = !to.exists();
        let any = |rng: &mut Rng| rng.pick(&all).map(|e| e.0.clone());
        let log = match self.rng.below(20) {
            0..=4 if free => {
                let new = self.token();
                fs::write(&to, &new).unwrap();
                format!("作る {to:?} {new}")
            }
            5 if free => {
                fs::create_dir(&to).unwrap();
                format!("フォルダ {to:?}")
            }
            6..=10 => {
                let Some(path) = self.rng.pick(&files).cloned() else { return };
                let how = self.edit(&path);
                format!("{how} {path:?}")
            }
            11..=13 => {
                let Some(from) = any(&mut self.rng) else { return };
                if !free || to.starts_with(&from) {
                    return;
                }
                fs::rename(&from, &to).unwrap();
                format!("動かす {from:?} → {to:?}")
            }
            14 => {
                let (Some(a), Some(b)) = (self.rng.pick(&files).cloned(), self.rng.pick(&files).cloned()) else { return };
                let temp = root.join(".swap");
                fs::rename(&a, &temp).unwrap();
                if a != b {
                    fs::rename(&b, &a).unwrap();
                }
                fs::rename(&temp, &b).unwrap();
                format!("入れ替える {a:?} {b:?}")
            }
            15 | 16 => {
                let Some(path) = any(&mut self.rng) else { return };
                self.removed(&path);
                if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) }.unwrap();
                format!("消す {path:?}")
            }
            17 if free => {
                let Some(from) = self.rng.pick(&files).cloned() else { return };
                fs::copy(&from, &to).unwrap();
                format!("写す {from:?} → {to:?}")
            }
            18 => {
                use std::os::unix::fs::PermissionsExt;
                let Some(path) = self.rng.pick(&files).cloned() else { return };
                let mode = fs::metadata(&path).unwrap().permissions().mode();
                fs::set_permissions(&path, fs::Permissions::from_mode(mode ^ 0o100)).unwrap();
                format!("実行の印 {path:?}")
            }
            // もう一方のフォルダへ
            19 if roots.len() > 1 => {
                let Some(from) = any(&mut self.rng) else { return };
                let other = roots.iter().find(|r| **r != root).unwrap();
                let to = other.join(from.file_name().unwrap());
                if to.exists() || from.file_name().unwrap() == ".eisdrive" {
                    return;
                }
                fs::rename(&from, &to).unwrap();
                format!("移す {from:?} → {to:?}")
            }
            _ => return,
        };
        self.log.push(format!("{d}: {log}"));
    }
    /// ディスクの呼び出しの直前に、その道を本人が触る
    fn meddle(&mut self, d: usize, call: &str, roots: &[PathBuf], path: &Path) {
        if !self.rng.one_in(25) || path.components().any(|c| c.as_os_str() == ".eisdrive") || path.ends_with(KEEP) {
            return;
        }
        let found: Vec<PathBuf> =
            roots.iter().map(|r| r.join(path)).filter(|p| p.parent().is_some_and(Path::is_dir) && !roots.contains(p)).collect();
        let Some(path) = self.rng.pick(&found).cloned() else { return };
        let log = if path.is_file() {
            match self.rng.below(4) {
                0 => {
                    self.removed(&path);
                    fs::remove_file(&path).unwrap();
                    "消す"
                }
                _ => self.edit(&path),
            }
        } else if !path.exists() {
            let new = self.token();
            fs::write(&path, new).unwrap();
            "作る"
        } else {
            return;
        };
        self.log.push(format!("{d}: （{call} の前に）{log} {path:?}"));
    }
    /// 直したあとのものまで、全部
    fn after(&self, text: &str) -> HashSet<String> {
        let mut out = HashSet::new();
        let mut left = vec![text.to_string()];
        while let Some(t) = left.pop() {
            if !out.contains(&t) {
                left.extend(self.next.get(&t).into_iter().flatten().cloned());
                out.insert(t);
            }
        }
        out
    }
}

struct Run {
    world: World,
    book: Rc<RefCell<Book>>,
    rng: Rng,
    steps: usize,
}

impl Run {
    fn new(seed: u64) -> Run {
        let mut rng = Rng(seed);
        let count = 2 + usize::from(rng.one_in(3));
        let areas = if rng.one_in(2) { &AREAS[..] } else { &AREAS[..1] };
        let limits = if rng.one_in(3) { Limits { files: 2, few: 1, ..Limits::default() } } else { Limits::default() };
        let mut world = World::with(count, areas, limits);
        let book = Book { rng: Rng(seed ^ 0x5eed), last: 0, made: Vec::new(), next: HashMap::new(), dead: HashSet::new(), log: Vec::new() };
        for &area in areas {
            world.devices[0].write(area, KEEP, "keep");
        }
        world.settle();
        let steps = number("SYNC_STEPS").unwrap_or(60) as usize;
        Run { world, book: Rc::new(RefCell::new(book)), rng, steps }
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
        for t in &book.made {
            let after = book.after(t);
            let gone = after.iter().any(|t| bins.contains(t) && buried.contains(&hash(t.as_bytes())));
            if !after.iter().any(|t| here.contains(t) || book.dead.contains(t)) && !gone {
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

fn one(seed: u64) -> Result<(), String> {
    let log: Rc<RefCell<Option<Rc<RefCell<Book>>>>> = Rc::default();
    let keep = log.clone();
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let mut run = Run::new(seed);
        *keep.borrow_mut() = Some(run.book.clone());
        for _ in 0..2 {
            run.chaos();
            run.check()?;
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
    if let Some(seed) = number("SYNC_SEED") {
        return one(seed).unwrap_or_else(|e| panic!("{e}"));
    }
    let (from, count) = (number("SYNC_FROM").unwrap_or(0), number("SYNC_SEEDS").unwrap_or(20));
    // 並列は2まで
    let half = |odd: u64| (from..from + count).filter(|s| s % 2 == odd).filter_map(|s| one(s).err()).take(5).collect::<Vec<_>>();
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

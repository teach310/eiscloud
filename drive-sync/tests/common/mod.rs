//! 試験の土台。本物の一時フォルダ、本物の `LocalDisk` と `Store` の上で、サーバー、ゴミ箱、画面は代わりを使う。
//!
//! どの口（ディスク、サーバー、ゴミ箱、記録に書く直前）も、呼ぶ回数を数えて、決めた回で「落ちる」。
//! ディスクの口では、本人の操作も割り込ませる。
#![allow(dead_code)]

pub mod book;

use eisdrive::gate::{Answer, Limits, Question, Root};
use eisdrive::name::{Os, ignored, normal};
use eisdrive::ports::{Ask, Bin, Disk, Part};
use eisdrive::state::{Blob, Scan, Server, Sort, Stat, There};
use eisdrive::tree::Place;
use eisdrive::{Hash, Id, plan::Settings};
use eisdrive_disk::local::{LocalDisk, digest};
use eisdrive_store::{Area, Store};
use eisdrive_sync::{Engine, Fetched, Remote, Report};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    pub fn pick<'a, T>(&mut self, from: &'a [T]) -> Option<&'a T> {
        if from.is_empty() { None } else { from.get(self.below(from.len())) }
    }
}

pub fn hash(bytes: &[u8]) -> Hash {
    digest(&mut &bytes[..], None).unwrap()
}

fn real_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

// ---- サーバーの代わり（`drive/tests/world` の `Cloud` と同じ決まり） ----

#[derive(Clone, Debug)]
pub struct Version {
    pub data: String,
    pub blob: Option<Blob>,
    pub uid: i64,
    pub stamp: i64,
    pub base: Option<i64>,
}

#[derive(Clone, Debug)]
pub enum Op {
    Put(Id, Version),
    Delete(Id, String, i64),
}

#[derive(Default)]
pub struct Cloud {
    pub items: BTreeMap<Id, Option<Version>>,
    pub tombs: BTreeMap<Id, (String, i64)>,
    gone: HashSet<String>,
    done: HashSet<i64>,
    /// 一度でも書かれた版の中身
    pub history: HashSet<Hash>,
    /// 件ごとの、書かれた版の中身
    pub versions: BTreeMap<Id, HashSet<Hash>>,
    uid: i64,
    covered: HashMap<i64, Vec<Hash>>,
    pub buried: HashSet<Hash>,
    /// 預けたファイル
    pub files: HashMap<String, Vec<u8>>,
}

impl Cloud {
    fn take(&mut self, op: &Op) {
        match op {
            Op::Put(id, v) => {
                if !self.done.insert(v.uid) {
                    return;
                }
                self.history.extend(v.blob.as_ref().map(|b| b.hash));
                self.versions.entry(id.clone()).or_default().extend(v.blob.as_ref().map(|b| b.hash));
                let old = self.items.get(id).cloned().flatten();
                if old.as_ref().is_none_or(|old| old.stamp <= v.stamp) {
                    if let Some(old) = old {
                        let mut covered = self.covered.get(&old.uid).cloned().unwrap_or_default();
                        if v.base != Some(old.uid) {
                            covered.extend(old.blob.map(|b| b.hash));
                        }
                        self.covered.insert(v.uid, covered);
                    }
                    self.items.insert(id.clone(), Some(v.clone()));
                }
            }
            Op::Delete(id, mark, seen) => {
                if self.gone.insert(mark.clone()) && self.items.get(id).cloned().flatten().is_some_and(|v| v.uid == *seen) {
                    self.buried.extend(self.covered.get(seen).into_iter().flatten());
                    self.items.insert(id.clone(), None);
                    self.tombs.insert(id.clone(), (mark.clone(), *seen));
                }
            }
        }
    }
}

/// 「自分だけ」と「家族」は、別々のサーバーの姿
pub type Clouds = Rc<RefCell<[Cloud; 2]>>;

/// 端末の、1つのまとまりの通信。落ちても残る
#[derive(Default)]
pub struct Net {
    view: BTreeMap<Id, Option<Version>>,
    tombs: BTreeMap<Id, (String, i64)>,
    pub queue: Vec<Op>,
    pub ready: bool,
    /// 次の `fetch` を、この回数だけ「取っている途中」にする
    pub busy: usize,
}

impl Net {
    pub fn sync(&mut self, cloud: &mut Cloud, lost: Option<usize>) {
        for op in self.queue.iter().take(lost.unwrap_or(usize::MAX)) {
            cloud.take(op);
        }
        if lost.is_none() {
            self.queue.clear();
            (self.view, self.tombs) = (cloud.items.clone(), cloud.tombs.clone());
            self.ready = true;
        }
    }
    fn current(&self, id: &str) -> Option<Version> {
        let queued = self.queue.iter().rev().find_map(|op| match op {
            Op::Put(i, v) if i == id => Some(Some(v.clone())),
            Op::Delete(i, ..) if i == id => Some(None),
            _ => None,
        });
        queued.unwrap_or_else(|| self.view.get(id).cloned().flatten())
    }
    pub fn server(&self) -> Server {
        let mut all: BTreeMap<&Id, (Option<&Version>, bool)> = self.view.iter().map(|(id, v)| (id, (v.as_ref(), false))).collect();
        let mut tombs = self.tombs.clone();
        for op in &self.queue {
            match op {
                Op::Put(id, v) => all.insert(id, (Some(v), true)),
                Op::Delete(id, mark, was) => {
                    tombs.insert(id.clone(), (mark.clone(), *was));
                    all.insert(id, (None, true))
                }
            };
        }
        all.into_iter()
            .map(|(id, (v, pending))| {
                let there = match v {
                    Some(v) => There::live(&v.data, v.blob.clone(), false, v.uid.to_string(), pending),
                    None => There::gone(&tombs[id].0, Some(&tombs[id].1.to_string())),
                };
                (id.clone(), there)
            })
            .collect()
    }
}

// ---- 落ちる、割り込む ----

/// 落ちたことにする
pub struct Crash;

#[derive(Default)]
pub struct Control {
    pub calls: u64,
    /// この回の呼び出しの前（false）か、あと（true）で落ちる
    pub crash: Option<(u64, bool)>,
    /// ディスクの呼び出しの前に、割り込む
    #[allow(clippy::type_complexity)]
    pub meddle: Option<Box<dyn FnMut(&'static str, Option<&Path>)>>,
    /// この名前の呼び出しは、エラーにする
    pub broken: HashSet<&'static str>,
    /// この名前の呼び出しを、この道に対して1回だけ、手元の記録のエラーにする（この回が途中で止まる）
    pub records_fail: Option<(&'static str, &'static str)>,
    /// この名前の呼び出しのうち、ビットの立った番目（はじめが0）を、1回だけエラーにする
    pub fail_some: Option<(&'static str, u32)>,
    /// `fail_some` の名前が、呼ばれた回数
    pub named: u32,
    /// いちばん後に版を聞かれた件。外す直前に必ず聞くので、次の `set_aside` はこの件
    pub asked: Option<(usize, Id)>,
    /// `old/` へ外したファイルの、まとまり、件、中身
    pub aside: HashSet<(usize, Id, Hash)>,
}

pub type Shared = Rc<RefCell<Control>>;

pub fn step<T>(
    control: &Shared,
    name: &'static str,
    path: Option<&Path>,
    disk: bool,
    act: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let (crash, n) = {
        let mut c = control.borrow_mut();
        c.calls += 1;
        (c.crash, c.calls)
    };
    if disk {
        let meddle = control.borrow_mut().meddle.take();
        if let Some(mut meddle) = meddle {
            meddle(name, path);
            control.borrow_mut().meddle = Some(meddle);
        }
    }
    let fails = control.borrow().records_fail.is_some_and(|(n, end)| n == name && path.is_some_and(|p| p.ends_with(end)));
    if fails {
        control.borrow_mut().records_fail = None;
        return Err(io::Error::other(eisdrive_store::Error::InUse));
    }
    let some = {
        let mut c = control.borrow_mut();
        match c.fail_some {
            Some((n, mask)) if n == name => {
                let at = c.named;
                c.named += 1;
                at < u32::BITS && mask & (1 << at) != 0
            }
            _ => false,
        }
    };
    if some || control.borrow().broken.contains(name) {
        return Err(io::Error::other("試験のエラー"));
    }
    if crash == Some((n, false)) {
        resume_unwind(Box::new(Crash));
    }
    let done = act();
    if crash == Some((n, true)) {
        resume_unwind(Box::new(Crash));
    }
    done
}

pub struct Faulty {
    pub disk: LocalDisk,
    pub control: Shared,
    /// ディスクの番号に足す。0 でなければ、別のディスクにあるように見える
    pub shift: u64,
}

macro_rules! wrap {
    ($($name:ident($($arg:ident: $type:ty),*) -> $out:ty, $path:expr;)*) => {$(
        fn $name(&self, $($arg: $type),*) -> io::Result<$out> {
            let path: Option<&Path> = $path;
            step(&self.control, stringify!($name), path, true, || self.disk.$name($($arg),*))
        }
    )*};
}

impl Disk for Faulty {
    wrap! {
        scan() -> Scan, None;
        prepare() -> (), None;
        stat(path: &Path) -> Option<(Sort, Stat)>, Some(path);
        list(dir: &Path) -> Option<Vec<OsString>>, None;
        hash(path: &Path) -> Option<(Hash, Stat)>, Some(path);
        read(path: &Path) -> Box<dyn Read>, Some(path);
        put_mark(new: &Path) -> (), None;
        keep_mode(new: &Path, like: &Path, exec: bool) -> (), Some(like);
        set_exec(path: &Path, ino: u64, hash: Hash, exec: bool) -> Option<Stat>, Some(path);
        exchange(a: &Path, b: &Path) -> (), Some(a);
        make_dir(path: &Path) -> Stat, Some(path);
        discard(part: Part, name: &str) -> (), None;
        sync(dir: &Path) -> (), Some(dir);
        full(path: &Path) -> PathBuf, Some(path);
        place(new: &Path, to: &Path) -> Stat, Some(to);
        swap(new: &Path, to: &Path) -> Stat, Some(to);
        rename(from: &Path, to: &Path) -> Stat, Some(from);
        clone_file(from: &Path, to: &Path) -> Option<Stat>, Some(from);
        remove_empty_dir(path: &Path) -> (), Some(path);
    }
    fn root(&self) -> io::Result<Root> {
        step(&self.control, "root", None, true, || {
            let root = self.disk.root()?;
            Ok(Root { device: root.device + self.shift, ..root })
        })
    }
    fn set_aside(&self, path: &Path, old: &Path) -> io::Result<()> {
        step(&self.control, "set_aside", Some(path), true, || {
            // 送らない名前のファイルを消すときの移動と、リンクやフォルダは、外した中身に数えない
            let junk = path.file_name().and_then(|n| n.to_str()).is_some_and(ignored);
            let full = self.disk.full(path).ok();
            let file = full.filter(|f| !junk && fs::symlink_metadata(f).is_ok_and(|m| m.is_file()));
            let content = file.and_then(|f| fs::read(f).ok());
            self.disk.set_aside(path, old)?;
            let mut control = self.control.borrow_mut();
            if let Some(content) = content
                && let Some((area, id)) = control.asked.take()
            {
                control.aside.insert((area, id, hash(&content)));
            }
            Ok(())
        })
    }
    fn create(&self, new: &Path, from: &mut dyn Read, mtime: i64, exec: bool) -> io::Result<(Hash, Stat)> {
        step(&self.control, "create", None, true, || self.disk.create(new, from, mtime, exec))
    }
}

/// フォルダの外へ移すゴミ箱
pub struct TestBin {
    dir: PathBuf,
    control: Shared,
    made: Cell<u32>,
}

impl TestBin {
    pub fn new(dir: PathBuf, control: Shared) -> TestBin {
        TestBin { dir, control, made: Cell::new(0) }
    }
}

impl Bin for TestBin {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        step(&self.control, "bin", None, true, || {
            loop {
                self.made.set(self.made.get() + 1);
                let at = self.dir.join(self.made.get().to_string());
                if !at.exists() {
                    fs::rename(path, &at)?;
                    break Ok(at);
                }
            }
        })
    }
}

pub struct Port {
    pub nets: Rc<RefCell<[Net; 2]>>,
    pub cloud: Clouds,
    temp: PathBuf,
    control: Shared,
}

fn index(area: Area) -> usize {
    match area {
        Area::Mine => 0,
        Area::Family => 1,
    }
}

fn unique() -> u64 {
    let mut bytes = [0; 8];
    fs::File::open("/dev/urandom").unwrap().read_exact(&mut bytes).unwrap();
    u64::from_le_bytes(bytes)
}

impl Remote for Port {
    fn state(&mut self, area: Area) -> io::Result<Option<Server>> {
        step(&self.control, "state", None, false, || {
            let net = &self.nets.borrow()[index(area)];
            Ok(net.ready.then(|| net.server()))
        })
    }
    fn version(&mut self, area: Area, id: &str) -> io::Result<Option<String>> {
        self.control.borrow_mut().asked = Some((index(area), id.into()));
        step(&self.control, "version", None, false, || Ok(self.nets.borrow()[index(area)].current(id).map(|v| v.uid.to_string())))
    }
    fn spool(&mut self, _: Area) -> io::Result<PathBuf> {
        step(&self.control, "spool", None, false, || Ok(self.temp.join(format!("spool-{:x}", unique()))))
    }
    fn upload(&mut self, area: Area, copy: &Path, want: Hash, size: u64) -> io::Result<String> {
        step(&self.control, "upload", None, false, || {
            let bytes = fs::read(copy)?;
            assert_eq!((hash(&bytes), bytes.len() as u64), (want, size), "渡された写しが違う");
            fs::remove_file(copy)?;
            let id = format!("file{:016x}", unique());
            self.cloud.borrow_mut()[index(area)].files.insert(id.clone(), bytes);
            Ok(id)
        })
    }
    fn put(&mut self, area: Area, id: &str, data: &str, file: Option<&Blob>, ver: Option<&str>) -> io::Result<bool> {
        step(&self.control, "put", None, false, || {
            let mut nets = self.nets.borrow_mut();
            let net = &mut nets[index(area)];
            let current = net.current(id);
            if current.as_ref().map(|v| v.uid.to_string()).as_deref() != ver {
                return Ok(false);
            }
            let cloud = &mut self.cloud.borrow_mut()[index(area)];
            let blob = file.map(|blob| {
                let bytes = &cloud.files[&blob.file];
                assert_eq!((blob.hash, blob.size), (hash(bytes), bytes.len() as u64), "渡されたハッシュや大きさが違う");
                blob.clone()
            });
            cloud.uid += 1;
            let stamp = real_now().max(current.as_ref().map_or(0, |v| v.stamp + 1));
            let version = Version { data: data.into(), blob, uid: cloud.uid, stamp, base: current.map(|v| v.uid) };
            net.queue.push(Op::Put(id.into(), version));
            Ok(true)
        })
    }
    fn delete(&mut self, area: Area, id: &str, ver: &str, mark: &str) -> io::Result<bool> {
        step(&self.control, "delete", None, false, || {
            let mut nets = self.nets.borrow_mut();
            let net = &mut nets[index(area)];
            if net.current(id).map(|v| v.uid.to_string()).as_deref() != Some(ver) {
                return Ok(false);
            }
            net.queue.push(Op::Delete(id.into(), mark.into(), ver.parse().unwrap()));
            Ok(true)
        })
    }
    fn fetch(&mut self, area: Area, _: &str, blob: &Blob) -> io::Result<Fetched> {
        step(&self.control, "fetch", None, false, || {
            let net = &mut self.nets.borrow_mut()[index(area)];
            if net.busy > 0 {
                net.busy -= 1;
                return Ok(Fetched::Busy);
            }
            let Some(bytes) = self.cloud.borrow()[index(area)].files.get(&blob.file).cloned() else { return Ok(Fetched::Failed) };
            let path = self.temp.join(format!("fetch-{:x}", unique()));
            fs::write(&path, bytes)?;
            Ok(Fetched::Ready(path))
        })
    }
    fn release(&mut self, _: Area, path: &Path) -> io::Result<()> {
        step(&self.control, "release", None, false, || fs::remove_file(path))
    }
}

/// 画面の代わり
#[derive(Default)]
pub struct Screen {
    pub shown: Vec<Question>,
    pub answers: Vec<(u64, Answer)>,
}

pub struct Asker(pub Rc<RefCell<Screen>>);

impl Ask for Asker {
    fn show(&self, questions: &[&Question]) {
        self.0.borrow_mut().shown = questions.iter().map(|q| (*q).clone()).collect();
    }
    fn answers(&self) -> Vec<(u64, Answer)> {
        std::mem::take(&mut self.0.borrow_mut().answers)
    }
}

// ---- 端末 ----

pub type Sync = Engine<Faulty, TestBin, Port, Asker>;

pub struct Device {
    pub base: PathBuf,
    pub nets: Rc<RefCell<[Net; 2]>>,
    pub cloud: Clouds,
    pub screen: Rc<RefCell<Screen>>,
    pub control: Shared,
    pub engine: Option<Sync>,
    pub areas: Vec<Area>,
    pub limits: Limits,
    /// このまとまりのフォルダは、別のディスクにあることにする。使い始める前に決める
    pub other_disk: Option<Area>,
}

pub fn folder_name(area: Area) -> &'static str {
    match area {
        Area::Mine => "mine",
        Area::Family => "family",
    }
}

impl Device {
    fn new(base: PathBuf, cloud: Clouds, areas: &[Area], limits: Limits) -> Device {
        for dir in ["mine", "family", "bin", "temp"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        let mut device = Device {
            base,
            nets: Rc::default(),
            cloud,
            screen: Rc::default(),
            control: Rc::default(),
            engine: None,
            areas: areas.to_vec(),
            limits,
            other_disk: None,
        };
        device.open();
        for &area in areas {
            device.engine().adopt(area).unwrap();
        }
        device
    }
    pub fn folder(&self, area: Area) -> PathBuf {
        self.base.join(folder_name(area))
    }
    /// 記録を開いて、`Engine` を作る
    pub fn open(&mut self) {
        self.engine = None;
        let mut store = Store::open(&self.base.join("state")).unwrap();
        let control = self.control.clone();
        store.before_write(Box::new(move || {
            step(&control, "store", None, false, || Ok(())).unwrap();
        }));
        let bin = TestBin { dir: self.base.join("bin"), control: self.control.clone(), made: Cell::new(0) };
        let port = Port { nets: self.nets.clone(), cloud: self.cloud.clone(), temp: self.base.join("temp"), control: self.control.clone() };
        let random = Box::new(|| {
            let mut bytes = [0; 16];
            bytes[..8].copy_from_slice(&unique().to_le_bytes());
            bytes[8..].copy_from_slice(&unique().to_le_bytes());
            bytes
        });
        let mut engine = Engine::new(store, bin, port, Asker(self.screen.clone()), random);
        for &area in &self.areas {
            let root = self.folder(area);
            let mut disk = LocalDisk::open(&root).unwrap();
            disk.quiet = 0;
            let place = Place { os: Os::Linux, root: root.as_os_str().len(), path: 4000 };
            let settings = Settings { place, limits: self.limits, offset: 0, most: None, large: 20 << 20, large_wait: 600_000 };
            let shift = u64::from(self.other_disk == Some(area));
            engine.add(area, Faulty { disk, control: self.control.clone(), shift }, settings);
        }
        self.engine = Some(engine);
    }
    pub fn engine(&mut self) -> &mut Sync {
        self.engine.as_mut().unwrap()
    }
    pub fn sync(&mut self) {
        let mut clouds = self.cloud.borrow_mut();
        for (net, cloud) in self.nets.borrow_mut().iter_mut().zip(clouds.iter_mut()) {
            net.sync(cloud, None);
        }
    }
    /// 1回見る。途中で落ちたら、開き直して None
    pub fn look(&mut self, now: i64) -> Option<Report> {
        let engine = self.engine.as_mut().unwrap();
        match catch_unwind(AssertUnwindSafe(|| engine.look(now))) {
            Ok(report) => Some(report),
            Err(payload) => {
                if !payload.is::<Crash>() {
                    resume_unwind(payload);
                }
                self.control.borrow_mut().crash = None;
                self.open();
                None
            }
        }
    }
    /// ディスクの上の `dir` の中の、道と中身。フォルダは中身なし
    pub fn files(&self, dir: &str) -> BTreeMap<String, Option<Vec<u8>>> {
        let mut out = BTreeMap::new();
        walk(&self.base.join(dir), "", &mut out);
        out
    }
    /// そろえるフォルダの中の、ファイルの道と中身（`.eisdrive` は除く）。フォルダは `/` で終わる
    pub fn shape(&self, area: Area) -> BTreeMap<String, String> {
        self.files(folder_name(area))
            .into_iter()
            .filter(|(path, _)| !path.starts_with(".eisdrive/"))
            .map(|(path, data)| (normal(&path), data.map(|d| String::from_utf8_lossy(&d).into_owned()).unwrap_or_default()))
            .collect()
    }
    pub fn write(&self, area: Area, path: &str, text: &str) {
        let path = self.folder(area).join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    pub fn read(&self, area: Area, path: &str) -> Option<String> {
        fs::read_to_string(self.folder(area).join(path)).ok()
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

/// いくつかの端末と、1つのサーバー
pub struct World {
    pub base: PathBuf,
    pub cloud: Clouds,
    pub devices: Vec<Device>,
    /// 本物の時計から、進めた分
    pub offset: i64,
}

impl Drop for World {
    fn drop(&mut self) {
        self.devices.clear();
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl World {
    pub fn new(count: usize, areas: &[Area]) -> World {
        World::with(count, areas, Limits::default())
    }
    pub fn with(count: usize, areas: &[Area], limits: Limits) -> World {
        let base = std::env::temp_dir().join(format!("eisdrive-sync-{:x}", unique()));
        let cloud: Clouds = Rc::default();
        let devices = (0..count).map(|i| Device::new(base.join(i.to_string()), cloud.clone(), areas, limits)).collect();
        World { base, cloud, devices, offset: 0 }
    }
    pub fn now(&self) -> i64 {
        real_now() + self.offset
    }
    /// つないで、1回見る
    pub fn round(&mut self, d: usize) -> Report {
        self.devices[d].sync();
        let now = self.now();
        let report = self.devices[d].look(now).expect("落ちない");
        self.devices[d].sync();
        report
    }
    /// この端末だけを、することがなくなるまで（時間は進めずに）見る。
    /// 中身を読んでから送るので、1回では終わらない
    pub fn run(&mut self, d: usize) -> Report {
        let mut report = self.round(d);
        for _ in 0..5 {
            if report.done == 0 {
                break;
            }
            report = self.round(d);
        }
        report
    }
    /// 全部つないで、することがなくなるまで回す。質問には「消してよい」と答える。落ち着かなければ、様子を返す
    pub fn try_settle(&mut self) -> Result<(), String> {
        let mut quiet = 0;
        let mut last = String::new();
        for _ in 0..100 {
            self.offset += 40_000;
            let mut any = false;
            for d in 0..self.devices.len() {
                self.devices[d].sync();
                let now = self.now();
                let Some(report) = self.devices[d].look(now) else {
                    any = true;
                    continue;
                };
                self.devices[d].sync();
                let device = &self.devices[d];
                let mut screen = device.screen.borrow_mut();
                if std::env::var_os("SYNC_TRACE").is_some() {
                    eprintln!("{d}: {} {:?} {:?} {:?}", report.done, report.folders, report.notes, device.nets.borrow()[0].queue);
                }
                let answers: Vec<_> = screen.shown.iter().map(|q| (q.no, Answer::Allow)).collect();
                let old = device
                    .areas
                    .iter()
                    .any(|&a| fs::read_dir(device.folder(a).join(".eisdrive/old")).is_ok_and(|mut d| d.next().is_some()));
                if report.done > 0 || !answers.is_empty() || old {
                    any = true;
                    last = format!("{d}: {} 個、old {old}、質問 {}、{:?} {:?}", report.done, answers.len(), report.folders, report.notes);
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
    pub fn settle(&mut self) {
        self.try_settle().unwrap();
    }
}

//! 試験の土台。メモリの中のディスク、サーバーの代わり、いくつかの端末。
//!
//! サーバーは、データの部屋の決まりのうち、ここで効くものだけをまねる：あとから書いたほうが残る、見ていない版は消えない、
//! 消した件への書き込みは残る、負けた版は履歴に残る。
#![allow(dead_code)]

use eisdrive::gate::{Answer, Gate, Limits, Topic};
use eisdrive::name::ignored;
use eisdrive::name::{Os, key, normal};
use eisdrive::node::Kind;
use eisdrive::off::{Off, Outside, Stage};
use eisdrive::plan::{Act, Before, Body, Input, Moving, Plan, Settings, plan};
use eisdrive::state::{Blob, Entry, Row, Rows, Scan, Server, Sort, Stat, There};
use eisdrive::tree::Place;
use eisdrive::{Hash, Id};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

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

/// 中身の印ごとに違うハッシュ
pub fn hash(token: u64) -> Hash {
    let mut rng = Rng(token);
    let mut out = [0; 32];
    out.chunks_mut(8).for_each(|c| c.copy_from_slice(&rng.next().to_le_bytes()));
    out
}
pub fn size(token: u64) -> u64 {
    10 + token % 3
}

#[derive(Clone, Debug, PartialEq)]
pub struct File {
    pub up: Option<u64>,
    pub name: String,
    pub sort: Sort,
    /// 中身。1つずつ違う印
    pub token: u64,
    pub mtime: i64,
    pub ctime: i64,
    pub exec: bool,
}

#[derive(Clone, Default)]
pub struct Fs {
    pub files: BTreeMap<u64, File>,
    pub last: u64,
    /// 大文字小文字と、濁点の表し方を区別しない
    pub loose: bool,
    pub busy: HashSet<u64>,
    pub unread: HashSet<u64>,
    pub read: HashMap<u64, (Stat, Hash)>,
}

/// 入れ替えの途中
const PARK: Option<u64> = Some(u64::MAX);

/// どの OS でも同じに見える形
fn shown(path: &str) -> String {
    path.split('/').map(|n| eisdrive::name::on_disk(&normal(n), Os::Windows, "")).collect::<Vec<_>>().join("/")
}

impl Fs {
    pub fn stat(&self, ino: u64) -> Stat {
        let f = &self.files[&ino];
        Stat { ino, size: if f.sort == Sort::File { size(f.token) } else { 0 }, mtime: f.mtime, ctime: f.ctime }
    }
    fn same(&self, a: &str, b: &str) -> bool {
        if self.loose { key(a) == key(b) } else { a == b }
    }
    pub fn at(&self, up: Option<u64>, name: &str) -> Option<u64> {
        self.files.iter().find(|(_, f)| f.up == up && self.same(&f.name, name)).map(|(i, _)| *i)
    }
    pub fn add(&mut self, up: Option<u64>, name: &str, sort: Sort, token: u64, now: i64) -> u64 {
        assert!(self.at(up, name).is_none(), "もうある: {name}");
        self.last += 1;
        self.files.insert(self.last, File { up, name: name.into(), sort, token, mtime: now, ctime: now, exec: false });
        self.last
    }
    pub fn within(&self, dir: u64, mut at: Option<u64>) -> bool {
        while let Some(i) = at {
            if i == dir {
                return true;
            }
            at = self.files.get(&i).and_then(|f| f.up);
        }
        false
    }
    pub fn under(&self, ino: u64) -> Vec<u64> {
        self.files.keys().copied().filter(|&i| self.within(ino, Some(i))).collect()
    }
    pub fn path(&self, ino: u64) -> String {
        let f = &self.files[&ino];
        match f.up {
            None => f.name.clone(),
            Some(up) => format!("{}/{}", self.path(up), f.name),
        }
    }
    pub fn find(&self, path: &str) -> Option<u64> {
        path.split('/').try_fold(None, |up, name| Some(Some(self.at(up, name)?)))?
    }
    pub fn scan(&self) -> (Scan, Vec<u64>) {
        let mut scan = Vec::new();
        let mut inos: Vec<u64> = Vec::new();
        let mut left: Vec<(Option<u64>, Option<usize>)> = vec![(None, None)];
        while let Some((dir, up)) = left.pop() {
            if dir.is_some_and(|d| self.unread.contains(&d)) {
                continue;
            }
            for (&ino, f) in self.files.iter().filter(|(_, f)| f.up == dir) {
                let stat = self.stat(ino);
                scan.push(Entry {
                    up,
                    name: Some(f.name.clone()),
                    sort: f.sort,
                    stat,
                    exec: (f.sort == Sort::File).then_some(f.exec),
                    hash: self.read.get(&ino).filter(|(s, _)| *s == stat).map(|(_, h)| *h),
                    calm: !self.busy.contains(&ino),
                    locked: false,
                    unread: self.unread.contains(&ino),
                });
                inos.push(ino);
                if f.sort == Sort::Dir {
                    left.push((Some(ino), Some(inos.len() - 1)));
                }
            }
        }
        (scan, inos)
    }
    /// 道、種類、中身、実行の印
    pub fn shape(&self) -> BTreeSet<(String, bool, u64, bool)> {
        self.files.iter().map(|(&i, f)| (shown(&self.path(i)), f.sort == Sort::Dir, f.token, f.exec)).collect()
    }
}

#[derive(Clone, Debug)]
pub struct Version {
    pub data: String,
    pub blob: Option<Blob>,
    pub uid: i64,
    pub stamp: i64,
    /// 書いたときに見えていた版
    pub base: Option<i64>,
}

#[derive(Clone, Debug)]
pub enum Op {
    Put(Id, Version),
    /// 件、この削除の番号、消す版
    Delete(Id, String, i64),
}

#[derive(Default)]
pub struct Cloud {
    pub items: BTreeMap<Id, Option<Version>>,
    /// 消した印：削除の番号と、消した版
    pub tombs: BTreeMap<Id, (String, i64)>,
    pub gone: HashSet<String>,
    /// 本人が、どこかの端末で「消してよい」と答えた削除の番号
    pub approved: HashSet<String>,
    pub done: HashSet<i64>,
    pub history: HashSet<Hash>,
    /// 件ごとの、いまの版と履歴の中身。本物のサーバーは、置き換えた版も、負けた版も、30日残す（試験の時間は、それより短い）
    pub versions: BTreeMap<Id, HashSet<Hash>>,
    pub uploads: usize,
    pub uid: i64,
    /// 件ごとに、書いた回数
    pub writes: usize,
    /// 版ごとに、見ないで上書きした中身
    covered: HashMap<i64, Vec<Hash>>,
    /// 見ないで上書きした人が、そのあと自分の版を消した。上書きされたほうの端末からは、ただ消されたように見える。
    /// 中身は、ゴミ箱と履歴に残る
    pub buried: HashSet<Hash>,
}

impl Cloud {
    fn take(&mut self, op: &Op) {
        match op {
            Op::Put(id, v) => {
                if !self.done.insert(v.uid) {
                    return;
                }
                self.writes += 1;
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
            Op::Delete(id, uid, seen) => {
                if self.gone.insert(uid.clone()) && self.items.get(id).cloned().flatten().is_some_and(|v| v.uid == *seen) {
                    self.buried.extend(self.covered.get(seen).into_iter().flatten());
                    self.items.insert(id.clone(), None);
                    self.tombs.insert(id.clone(), (uid.clone(), *seen));
                }
            }
        }
    }
}

pub struct Device {
    pub fs: Fs,
    pub rows: Rows,
    pub gate: Gate,
    pub settings: Settings,
    pub view: BTreeMap<Id, Option<Version>>,
    pub tombs: BTreeMap<Id, (String, i64)>,
    /// 本人が「消してよい」と答えたもの：件と、見せた版の印（プログラムの記録とは別に、試験が持つ）
    pub said: HashSet<(Topic, Id, Option<String>)>,
    pub queue: Vec<Op>,
    pub skew: i64,
    pub bin: Vec<u64>,
    pub ready: bool,
    /// オフのフォルダ
    pub off: Off,
    /// オフで外した中身のうち、外した時点で、サーバーのその件のいまの中身だったもの
    pub removed: Vec<(Id, u64)>,
}

pub fn settings(os: Os) -> Settings {
    Settings {
        place: Place { os, root: 20, path: 1000 },
        limits: Limits::default(),
        offset: 0,
        most: None,
        large: 20 << 20,
        large_wait: 600_000,
    }
}

impl Device {
    pub fn new(os: Os) -> Device {
        Device {
            fs: Fs { loose: os != Os::Linux, ..Fs::default() },
            rows: Rows::new(),
            gate: Gate::default(),
            settings: settings(os),
            view: BTreeMap::new(),
            tombs: BTreeMap::new(),
            said: HashSet::new(),
            queue: Vec::new(),
            skew: 0,
            bin: Vec::new(),
            ready: false,
            off: Off::new(),
            removed: Vec::new(),
        }
    }
    pub fn server(&self) -> Server {
        let mut all: BTreeMap<&Id, (Option<&Version>, bool)> = self.view.iter().map(|(id, v)| (id, (v.as_ref(), false))).collect();
        let mut tombs = self.tombs.clone();
        for op in &self.queue {
            match op {
                Op::Put(id, v) => all.insert(id, (Some(v), true)),
                Op::Delete(id, uid, was) => {
                    tombs.insert(id.clone(), (uid.clone(), *was));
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
    fn current(&self, id: &Id) -> Option<Version> {
        let queued = self.queue.iter().rev().find_map(|op| match op {
            Op::Put(i, v) if i == id => Some(Some(v.clone())),
            Op::Delete(i, ..) if i == id => Some(None),
            _ => None,
        });
        queued.unwrap_or_else(|| self.view.get(id).cloned().flatten())
    }
    /// `lost`：この数だけ届いたところで切れて、返事は来なかった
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
    pub fn think(&mut self, now: i64, rng: &mut Rng) -> (Plan, Vec<u64>, Scan) {
        let (scan, inos) = self.fs.scan();
        let server = self.server();
        let moving = Moving::default();
        let input = Input {
            now: now + self.skew,
            settings: &self.settings,
            rows: &self.rows,
            scan: &scan,
            server: &server,
            moving: &moving,
            off: &self.off,
        };
        let mut fresh = || format!("{:016x}", rng.next());
        let plan = plan(&input, &mut self.gate, &mut fresh);
        self.safe(&plan, &server, &scan);
        for id in &plan.cleared {
            self.off.insert(id.clone(), Stage::Removed);
        }
        (plan, inos, scan)
    }
    /// オフのために、サーバーから消すことも、サーバーにない中身を外すこともない
    fn safe(&self, plan: &Plan, server: &Server, scan: &Scan) {
        let outside = Outside::of(server, &self.rows, &self.off);
        for act in &plan.acts {
            match act {
                Act::Delete { id, .. } => {
                    assert!(server.get(id).and_then(There::as_live).is_none() || !outside.has(id), "オフのものを消す {id}");
                }
                Act::Remove { id, entry, old } => {
                    let live = server[id].as_live().expect("生きている件だけを外す");
                    assert!(outside.has(id) && !live.pending && !live.missing, "外せないものを外す {id}");
                    assert_eq!(live.blob.as_ref().map(|b| b.hash), old.hash, "サーバーにない中身を外す {id}");
                    assert_eq!(scan[*entry].hash.or(old.hash), old.hash, "読んだ中身と違う {id}");
                }
                _ => {}
            }
        }
    }
    /// 一覧のとおりにする。`stop` 番目をしたところで落ちる（`Put` は控えを先に、ほかはあとに書くので、間で落ちると、片方だけになる）
    pub fn act(&mut self, plan: &Plan, inos: &[u64], scan: &Scan, cloud: &mut Cloud, now: i64, stop: Option<usize>) {
        self.asked(plan, cloud);
        let clock = now + self.skew;
        let mut dirs: HashMap<Id, u64> = plan
            .item
            .iter()
            .enumerate()
            .filter_map(|(e, id)| Some((id.clone()?, inos[e])))
            .filter(|(_, i)| self.fs.files.contains_key(i))
            .collect();
        let still = |fs: &Fs, e: usize| {
            let ino = inos[e];
            fs.files.get(&ino).is_some_and(|f| {
                fs.stat(ino) == scan[e].stat && Some(&f.name) == scan[e].name.as_ref() && f.up == scan[e].up.map(|u| inos[u])
            })
        };
        // 触る直前に、中身も読んで比べる。違っていたら、次の一覧に入れる
        let intact = |fs: &mut Fs, e: usize, old: &Before| {
            let ino = inos[e];
            if !still(fs, e) || fs.stat(ino) != old.stat {
                return false;
            }
            let now = hash(fs.files[&ino].token);
            let same = old.hash.is_none_or(|h| h == now);
            if !same {
                fs.read.insert(ino, (old.stat, now));
            }
            same
        };
        if self.moves(plan, inos, scan, &dirs, clock, stop) {
            return;
        }
        for (n, a) in plan.acts.iter().enumerate() {
            let crash = stop == Some(n);
            if stop.is_some_and(|s| n > s) {
                return;
            }
            match a {
                Act::Read { entry } => {
                    if still(&self.fs, *entry) {
                        let ino = inos[*entry];
                        self.fs.read.insert(ino, (self.fs.stat(ino), hash(self.fs.files[&ino].token)));
                    }
                }
                Act::Put { id, node, body, ver, row } => {
                    let current = self.current(id);
                    if current.as_ref().map(|v| v.uid.to_string()) != *ver {
                        continue;
                    }
                    let mut blob = match body {
                        Body::Send(e) if !still(&self.fs, *e) => continue,
                        Body::Keep => current.as_ref().and_then(|v| v.blob.clone()),
                        _ => row.as_ref().and_then(|r| r.blob.clone()),
                    };
                    cloud.uid += 1;
                    if let Body::Send(e) = body {
                        let token = self.fs.files[&inos[*e]].token;
                        if row.as_ref().and_then(|r| r.blob.as_ref()).map(|b| b.hash) != Some(hash(token)) {
                            self.fs.read.insert(inos[*e], (self.fs.stat(inos[*e]), hash(token)));
                            continue;
                        }
                        cloud.uploads += 1;
                        blob = Some(Blob { file: format!("file-{:016}", cloud.uid), hash: hash(token), size: size(token) });
                    }
                    if let (Body::Reuse(file), Some(blob)) = (body, &mut blob) {
                        // 中身は、履歴に戻したものかもしれない
                        blob.file = file.clone();
                        if let Some(h) = self.view.values().flatten().filter_map(|v| v.blob.as_ref()).find(|b| b.file == *file) {
                            *blob = h.clone();
                        }
                    }
                    assert_eq!(blob.is_some(), node.kind == Kind::File, "中身のないファイル");
                    let stamp = clock.max(current.as_ref().map_or(0, |v| v.stamp + 1));
                    let version = Version {
                        data: eisdrive::node::write(node),
                        blob: blob.clone(),
                        uid: cloud.uid,
                        stamp,
                        base: current.map(|v| v.uid),
                    };
                    if !crash {
                        self.queue.push(Op::Put(id.clone(), version));
                    }
                    if let Some(row) = row {
                        let mut row = (**row).clone();
                        if let (Some(r), Some(b)) = (&mut row.blob, blob)
                            && r.hash == b.hash
                        {
                            r.file = b.file;
                        }
                        self.rows.insert(id.clone(), row);
                    }
                }
                Act::Agree { id, data } => {
                    cloud.uid += 1;
                    let version = Version { data: data.clone(), blob: None, uid: cloud.uid, stamp: clock, base: None };
                    self.queue.push(Op::Put(id.clone(), version));
                }
                Act::Delete { id, ver, mark } => {
                    if self.current(id).map(|v| v.uid.to_string()).as_ref() == Some(ver) {
                        if self.said.contains(&(Topic::DeletedHere, id.clone(), Some(ver.clone()))) {
                            cloud.approved.insert(mark.clone());
                        }
                        self.queue.push(Op::Delete(id.clone(), mark.clone(), ver.parse().unwrap()));
                        if !crash {
                            self.rows.remove(id);
                        }
                    }
                }
                Act::Make { id, row } => {
                    let up = match &row.spot.parent {
                        None => None,
                        Some(p) => match dirs.get(p) {
                            None => continue,
                            some => some.copied(),
                        },
                    };
                    if up.is_some_and(|u| !self.fs.files.contains_key(&u)) || self.fs.at(up, &row.spot.name).is_some() {
                        continue;
                    }
                    let token = row.blob.as_ref().map_or(0, cloud_token);
                    let sort = if row.node.kind == Kind::Dir { Sort::Dir } else { Sort::File };
                    let ino = self.fs.add(up, &row.spot.name, sort, token, clock);
                    self.fs.files.get_mut(&ino).unwrap().exec = row.node.exec;
                    dirs.insert(id.clone(), ino);
                    self.save(id, row, ino, clock, crash);
                }
                Act::Replace { id, entry, old, row } => {
                    if intact(&mut self.fs, *entry, old) {
                        // 入れ替えると、番号が替わる
                        let mut f = self.fs.files.remove(&inos[*entry]).unwrap();
                        f.token = cloud_token(row.blob.as_ref().unwrap());
                        (f.exec, f.mtime, f.ctime) = (row.node.exec, clock, clock);
                        self.fs.last += 1;
                        let ino = self.fs.last;
                        self.fs.files.insert(ino, f);
                        self.save(id, row, ino, clock, crash);
                    }
                }
                Act::Mode { id, entry, row } => {
                    if still(&self.fs, *entry) {
                        let f = self.fs.files.get_mut(&inos[*entry]).unwrap();
                        (f.exec, f.ctime) = (row.node.exec, clock);
                        self.save(id, row, inos[*entry], clock, crash);
                    }
                }
                Act::Aside { id, entry, name } => {
                    let up = scan[*entry].up.map(|u| inos[u]);
                    if still(&self.fs, *entry) && self.fs.at(up, name).is_none() {
                        if let Some(id) = id {
                            self.rows.remove(id);
                        }
                        if !crash {
                            let f = self.fs.files.get_mut(&inos[*entry]).unwrap();
                            (f.name, f.ctime) = (name.clone(), clock);
                        }
                    }
                }
                Act::Trash { entry, old, all, .. } => {
                    let ino = inos[*entry];
                    let same = old.iter().all(|(e, old)| intact(&mut self.fs, *e, old));
                    if same && self.fs.under(ino).len() == old.len() {
                        for i in self.fs.under(ino) {
                            self.bin.push(self.fs.files.remove(&i).unwrap().token);
                        }
                        // 移したあとに落ちても、開き直したときに行を消す（本体の `recover` と同じく、中の件の行も）
                        let mut gone = all.clone();
                        if crash {
                            let mut at = 0;
                            while at < gone.len() {
                                let inside: Vec<Id> = self
                                    .rows
                                    .iter()
                                    .filter(|(id, r)| r.spot.parent.as_ref() == Some(&gone[at]) && !gone.contains(id))
                                    .map(|(id, _)| id.clone())
                                    .collect();
                                gone.extend(inside);
                                at += 1;
                            }
                        }
                        self.rows.retain(|id, _| !gone.contains(id));
                    }
                }
                Act::Know { id, row } => drop(self.rows.insert(id.clone(), (**row).clone())),
                Act::Forget { id } => drop(self.rows.remove(id)),
                Act::Remove { id, entry, old } => {
                    let ino = inos[*entry];
                    // OS が作るものだけが残るフォルダは、それごと外す
                    let under = self.fs.under(ino);
                    if intact(&mut self.fs, *entry, old) && under.iter().all(|&i| i == ino || ignored(&self.fs.files[&i].name)) {
                        if self.fs.files[&ino].sort == Sort::File {
                            let token = self.fs.files[&ino].token;
                            // 消した中身は、サーバーにある
                            assert!(cloud.history.contains(&hash(token)), "サーバーにない中身を消した #{token}");
                            let now_there = cloud.items.get(id).and_then(Option::as_ref).and_then(|v| v.blob.as_ref());
                            if now_there.is_some_and(|b| b.hash == hash(token)) {
                                self.removed.push((id.clone(), token));
                            }
                        }
                        for i in under {
                            self.fs.files.remove(&i);
                        }
                        if !crash {
                            self.rows.remove(id);
                        }
                    }
                }
                Act::Move { .. } => {}
            }
        }
    }
    fn save(&mut self, id: &Id, row: &Row, ino: u64, now: i64, crash: bool) {
        if !crash {
            let mut row = row.clone();
            (row.spot.stat, row.spot.seen) = (self.fs.stat(ino), now);
            self.rows.insert(id.clone(), row);
        }
    }
    /// 名前の変更は、まとめてする。互いの場所へ動くものは、仮の場所を通す。
    /// `stop` 番目が名前の変更なら、動かしたが控えを進める前に落ちる（true）
    fn moves(&mut self, plan: &Plan, inos: &[u64], scan: &Scan, dirs: &HashMap<Id, u64>, now: i64, stop: Option<usize>) -> bool {
        let list: Vec<_> = plan
            .acts
            .iter()
            .enumerate()
            .filter_map(|(n, a)| match a {
                Act::Move { id, entry, row } => Some((n, id, inos[*entry], *entry, row)),
                _ => None,
            })
            .collect();
        let mut left: HashSet<u64> = list.iter().map(|m| m.2).collect();
        for (n, id, ino, entry, row) in list {
            left.remove(&ino);
            let Some(f) = self.fs.files.get(&ino) else { continue };
            let parked = f.up == PARK;
            let changed = !parked && (Some(&f.name) != scan[entry].name.as_ref() || f.up != scan[entry].up.map(|u| inos[u]));
            let up = match &row.spot.parent {
                None => Some(None),
                Some(p) => dirs.get(p).filter(|d| self.fs.files.contains_key(d)).map(|d| Some(*d)),
            };
            let ok = !changed && up.is_some_and(|up| !self.fs.within(ino, up));
            let other = up.and_then(|up| self.fs.at(up, &row.spot.name)).filter(|o| *o != ino);
            if ok && other.is_none_or(|o| left.contains(&o)) {
                if let Some(o) = other {
                    self.fs.files.get_mut(&o).unwrap().up = PARK;
                }
                let f = self.fs.files.get_mut(&ino).unwrap();
                (f.up, f.name, f.ctime) = (up.unwrap(), row.spot.name.clone(), now);
                // 仮の場所に残る形は、ディスクの側の記録が続きをするので、ここでは作らない
                let crash = stop == Some(n) && self.fs.files.values().all(|f| f.up != PARK);
                self.save(id, row, ino, now, crash);
                if crash {
                    return true;
                }
            } else if parked {
                // 動かせなかった。空いている名前で戻す
                let back = scan[entry].up.map(|u| inos[u]).filter(|u| self.fs.files.contains_key(u) && !self.fs.within(ino, Some(*u)));
                let name = self.fs.files[&ino].name.clone();
                let name = if self.fs.at(back, &name).is_some() {
                    eisdrive::name::numbered(&name, |k| self.fs.files.values().any(|f| key(&f.name) == k))
                } else {
                    name
                };
                let f = self.fs.files.get_mut(&ino).unwrap();
                (f.up, f.name) = (back, name);
            }
        }
        assert!(self.fs.files.values().all(|f| f.up != PARK), "仮の場所に残った");
        false
    }
    /// 答えのない分が、多く消えたのに、聞かずにゴミ箱へ行くことはない。プログラムの数え方とは別に、ここで数える
    fn asked(&self, plan: &Plan, cloud: &Cloud) {
        let server = self.server();
        let file = |id: &&Id| self.rows.get(*id).is_some_and(|r| r.node.kind == Kind::File);
        let (mut open, mut done) = (0, 0);
        for id in plan.acts.iter().filter_map(|a| if let Act::Trash { all, .. } = a { Some(all) } else { None }).flatten().filter(file) {
            match server.get(id) {
                Some(There::Gone(Some(mark))) if cloud.approved.contains(mark.split('.').next().unwrap()) => done += 1,
                Some(There::Gone(_)) => open += 1,
                _ => {}
            }
        }
        let total = self.rows.values().filter(|r| r.node.kind == Kind::File).count() - done;
        let l = &self.settings.limits;
        assert!(open < l.files && (open < l.few || open * l.part < total), "聞かずに {open} 個をゴミ箱へ移そうとした（全体 {total}）");
    }
    /// 出ている質問に答える。質問がなければ false
    pub fn say(&mut self, cloud: &mut Cloud, no: u64, answer: Answer) -> bool {
        let Some(q) = self.gate.questions.values().find(|q| q.no == no).cloned() else { return false };
        if answer == Answer::Allow {
            self.said.extend(q.ids.iter().map(|(id, mark)| (q.topic, id.clone(), mark.clone())));
            if q.topic == Topic::DeletedThere {
                cloud.approved.extend(q.ids.values().flatten().map(|m| m.split('.').next().unwrap().to_string()));
            }
        }
        self.gate.answer(no, answer)
    }
    /// 同期して、考えて、する
    pub fn step(&mut self, cloud: &mut Cloud, now: i64, rng: &mut Rng) -> Plan {
        self.sync(cloud, None);
        let (plan, inos, scan) = self.think(now, rng);
        self.act(&plan, &inos, &scan, cloud, now, None);
        plan
    }
}

thread_local! { static TOKENS: std::cell::RefCell<HashMap<Hash, u64>> = std::cell::RefCell::default(); }
/// 新しい中身の印。ハッシュから引けるようにしておく
pub fn token(n: u64) -> u64 {
    TOKENS.with_borrow_mut(|t| t.insert(hash(n), n));
    n
}
pub fn cloud_token(blob: &Blob) -> u64 {
    TOKENS.with_borrow(|t| t[&blob.hash])
}

/// 全部つないで、することがなくなるまで回す
pub fn settle(devices: &mut [Device], cloud: &mut Cloud, now: &mut i64, rng: &mut Rng, log: &mut Vec<String>) {
    let mut quiet = 0;
    for round in 0.. {
        assert!(
            round < 80,
            "落ち着かない: {:?}",
            devices.iter_mut().map(|d| d.think(*now, rng).0.acts.iter().map(short).collect::<Vec<_>>()).collect::<Vec<_>>()
        );
        *now += 40_000;
        let mut any = false;
        for (i, d) in devices.iter_mut().enumerate() {
            let acts = d.step(cloud, *now, rng).acts;
            any |= !acts.is_empty();
            log.push(format!("  {i}: {:?}", acts.iter().map(short).collect::<Vec<_>>()));
            for topic in [Topic::DeletedHere, Topic::DeletedThere, Topic::ChangedHere] {
                if let Some(no) = d.gate.questions.get(&topic).map(|q| q.no) {
                    d.say(cloud, no, Answer::Allow);
                    any = true;
                }
            }
            any |= !d.queue.is_empty() || d.gate.holding.is_some();
        }
        quiet = if any { 0 } else { quiet + 1 };
        if quiet == 2 {
            return;
        }
    }
}

/// 読みやすい短い形
pub fn short(act: &Act) -> String {
    let t = |b: &Option<Blob>| b.as_ref().map_or("フォルダ".into(), |b| format!("#{}", cloud_token(b)));
    match act {
        Act::Read { entry } => format!("読む {entry}"),
        Act::Put { id, node, body, row, .. } => {
            let what = row.as_ref().map(|r| t(&r.blob)).unwrap_or_default();
            format!(
                "書く {}:{:?}/{} p{} c{} {what} {body:?}",
                &id[..4],
                node.parent.as_ref().map(|p| &p[..4]),
                node.name,
                node.place,
                node.content
            )
        }
        Act::Agree { .. } => "答えを伝える".into(),
        Act::Delete { id, .. } => format!("消す {}", &id[..4]),
        Act::Make { id, row } => format!("置く {} {} {}", &id[..4], row.spot.name, t(&row.blob)),
        Act::Replace { id, row, .. } => format!("替える {} {}", &id[..4], t(&row.blob)),
        Act::Move { id, row, .. } => format!("動かす {} → {:?}/{}", &id[..4], row.spot.parent.as_ref().map(|p| &p[..4]), row.spot.name),
        Act::Mode { id, .. } => format!("印 {}", &id[..4]),
        Act::Aside { id, name, .. } => format!("両方残す {:?} {name}", id.as_ref().map(|i| &i[..4])),
        Act::Trash { all, .. } => format!("ゴミ箱 {:?}", all.iter().map(|i| &i[..4]).collect::<Vec<_>>()),
        Act::Know { id, row } => format!(
            "知る {} {} p{} c{} {} 自{} 済{}",
            &id[..4],
            row.node.name,
            row.node.place,
            row.node.content,
            t(&row.blob),
            row.mine,
            row.confirmed
        ),
        Act::Forget { id } => format!("忘れる {}", &id[..4]),
        Act::Remove { id, .. } => format!("外す {}", &id[..4]),
    }
}

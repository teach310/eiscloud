//! 乱数で、何台かの端末と本人の操作を混ぜる。同じ種なら、同じ結果になる。
//!
//! `DRIVE_SEEDS=100000 cargo test -p eisdrive --release --test random` で長く回せる。`DRIVE_SEED=<種>` で、1つだけ回す。

mod world;

use eisdrive::gate::Answer;
use eisdrive::name::Os;
use eisdrive::node::Kind;
use eisdrive::off::{Outside, Stage};
use eisdrive::plan::Plan;
use eisdrive::state::{Scan, Sort, There};
use std::collections::{HashMap, HashSet};
use world::*;

struct Run {
    rng: Rng,
    now: i64,
    cloud: Cloud,
    devices: Vec<Device>,
    last: u64,
    steps: usize,
    /// 直したあとの中身
    next: HashMap<u64, Vec<u64>>,
    /// 本人が消した中身
    dead: HashSet<u64>,
    /// 開いたままのアプリが、時刻を変えずに書いているもの（端末、番号）
    mapped: HashSet<(usize, u64)>,
    /// フォルダのオフとオンを混ぜる
    toggles: bool,
    log: Vec<String>,
}

const NAMES: &[&str] = &["a.txt", "A.txt", "b.txt", "か\u{3099}.txt", "が.txt", "c", "d:e", "CON", "写真", "写真 (2)"];

impl Run {
    fn new(seed: u64) -> Run {
        let mut rng = Rng(seed);
        let count = 2 + rng.below(2);
        let devices = (0..count)
            .map(|_| {
                let os = [Os::Mac, Os::Linux, Os::Windows][rng.below(3)];
                let mut d = Device::new(os);
                d.skew = rng.below(3) as i64 * 100_000 - 100_000;
                if rng.one_in(3) {
                    (d.settings.limits.files, d.settings.limits.few) = (4, 3);
                }
                d
            })
            .collect();
        Run {
            rng,
            now: 1_800_000_000_000,
            cloud: Cloud::default(),
            devices,
            last: 0,
            steps: number("DRIVE_STEPS").unwrap_or(60) as usize,
            next: HashMap::new(),
            dead: HashSet::new(),
            mapped: HashSet::new(),
            toggles: false,
            log: Vec::new(),
        }
    }
    fn token(&mut self) -> u64 {
        self.last += 1;
        token(self.last)
    }
    fn user(&mut self, d: usize) {
        self.now += self.rng.below(5000) as i64;
        let now = self.now + self.devices[d].skew;
        let new = self.token();
        let rng = &mut self.rng;
        let windows = self.devices[d].settings.place.os == Os::Windows;
        let fs = &mut self.devices[d].fs;
        let all: Vec<u64> = fs.files.keys().copied().collect();
        let files: Vec<u64> = all.iter().copied().filter(|i| fs.files[i].sort == Sort::File).collect();
        let mut dirs: Vec<Option<u64>> = all.iter().copied().filter(|i| fs.files[i].sort == Sort::Dir).map(Some).collect();
        dirs.push(None);
        let up = *rng.pick(&dirs).unwrap();
        let usable = if windows { &NAMES[..6] } else { NAMES };
        let name = *rng.pick(usable).unwrap();
        let free = fs.at(up, name).is_none();
        let log = match rng.below(20) {
            0..=4 if free => {
                fs.add(up, name, Sort::File, new, now);
                format!("作る {name} #{new}")
            }
            5 | 6 if free => {
                fs.add(up, name, Sort::Dir, 0, now);
                format!("フォルダ {name}")
            }
            7..=10 => {
                let Some(&ino) = rng.pick(&files) else { return };
                let mut f = fs.files[&ino].clone();
                self.next.entry(f.token).or_default().push(new);
                let log = format!("直す {} #{} → #{new}", fs.path(ino), f.token);
                if size(f.token) == size(new) && rng.one_in(2) {
                    // 開いたままのアプリが、時刻を変えずに書いた。閉じると、ctime だけが進む
                    fs.files.get_mut(&ino).unwrap().token = new;
                    self.mapped.insert((d, ino));
                    self.log.push(format!("{d}: 時刻を変えずに{log}"));
                    return;
                }
                (f.token, f.mtime, f.ctime) = (new, now, now);
                let to = if rng.one_in(3) {
                    // 別名で書いて、置き換えるアプリ
                    fs.files.remove(&ino);
                    fs.last += 1;
                    fs.last
                } else {
                    ino
                };
                fs.files.insert(to, f);
                log
            }
            11..=13 => {
                let Some(&ino) = rng.pick(&all) else { return };
                if up.is_some_and(|u| fs.within(ino, Some(u))) || !free && fs.at(up, name) != Some(ino) {
                    return;
                }
                let log = format!("動かす {} → {:?}/{name}", fs.path(ino), up.map(|u| fs.path(u)));
                let f = fs.files.get_mut(&ino).unwrap();
                (f.up, f.name, f.ctime) = (up, name.into(), now);
                log
            }
            14 => {
                let (Some(&a), Some(&b)) = (rng.pick(&files), rng.pick(&files)) else { return };
                if a == b {
                    return;
                }
                let log = format!("入れ替える {} と {}", fs.path(a), fs.path(b));
                let (fa, fb) = (fs.files[&a].clone(), fs.files[&b].clone());
                for (i, to) in [(a, &fb), (b, &fa)] {
                    let f = fs.files.get_mut(&i).unwrap();
                    (f.up, f.name, f.ctime) = (to.up, to.name.clone(), now);
                }
                log
            }
            15 | 16 => {
                let Some(&ino) = rng.pick(&all) else { return };
                let log = format!("消す {}", fs.path(ino));
                for i in fs.under(ino) {
                    let f = fs.files.remove(&i).unwrap();
                    if f.sort == Sort::File {
                        self.dead.insert(f.token);
                    }
                }
                log
            }
            17 if free => {
                let Some(&ino) = rng.pick(&files) else { return };
                let token = fs.files[&ino].token;
                fs.add(up, name, Sort::File, token, now);
                format!("写す #{token} → {name}")
            }
            18 => {
                let Some(&ino) = rng.pick(&files) else { return };
                let f = fs.files.get_mut(&ino).unwrap();
                (f.exec, f.ctime) = (!f.exec, now);
                format!("実行の印 {}", fs.path(ino))
            }
            19 => {
                let Some(&ino) = rng.pick(&all) else { return };
                if rng.one_in(2) {
                    fs.busy.insert(ino)
                } else {
                    fs.unread.insert(ino)
                };
                format!("見えなくする {}", fs.path(ino))
            }
            _ => return,
        };
        self.log.push(format!("{d}: {log}"));
    }
    /// サーバーのフォルダを1つ選んで、オフとオンを切り替える
    fn toggle(&mut self) {
        let d = self.rng.below(self.devices.len());
        let server = self.devices[d].server();
        let dirs: Vec<_> = server.iter().filter(|(_, t)| t.as_live().is_some_and(|l| l.node.kind == Kind::Dir)).collect();
        let Some(&(id, _)) = self.rng.pick(&dirs) else { return };
        let off = &mut self.devices[d].off;
        let was = off.remove(id).is_some();
        if !was {
            off.insert(id.clone(), Stage::Removing);
        }
        self.log.push(format!("{d}: {} {}", if was { "オン" } else { "オフ" }, &id[..4]));
    }
    fn old(&mut self, times: u64) {
        if times == 0 {
            return;
        }
        let mut inos = Vec::new();
        for name in ["a.txt", "b.txt"] {
            let new = self.token();
            inos.push(self.devices[0].fs.add(None, name, Sort::File, new, self.now));
        }
        for n in 0..=times {
            for &ino in inos.iter().filter(|_| n > 0) {
                let new = self.token();
                self.now += 10_000;
                let f = self.devices[0].fs.files.get_mut(&ino).unwrap();
                self.next.entry(f.token).or_default().push(new);
                (f.token, f.mtime, f.ctime) = (new, self.now, self.now);
            }
            settle(&mut self.devices, &mut self.cloud, &mut self.now, &mut self.rng, &mut self.log);
        }
        self.log.clear();
    }
    /// することも、知らせも、質問も、待ちもない回は、サーバー、控え、フォルダがそろっている（「そろっています」と出るため）
    fn quiet(&self, d: usize, plan: &Plan, inos: &[u64], scan: &Scan) -> Result<(), String> {
        let device = &self.devices[d];
        if !plan.acts.is_empty() || !plan.notes.is_empty() || !device.gate.questions.is_empty() || plan.waiting {
            return Ok(());
        }
        let server = device.server();
        let outside = Outside::of(&server, &device.rows, &device.off);
        // 読めないもの、読めないフォルダがある回は見ない。見えないものは消したことにせず、それに絡む移動や直しも待つ。
        // 書いている途中のものがある回も見ない（フォルダの変化の合図と確認の見直しで扱う）
        let fs = &device.fs;
        if inos.iter().any(|i| fs.unread.contains(i) || fs.busy.contains(i)) {
            return Ok(());
        }
        let fail = |what: String| Err(format!("{d}: 何もしないのに、そろっていない：{what}"));
        for (id, there) in &server {
            let Some(live) = there.as_live() else { continue };
            match device.rows.get(id) {
                Some(_) if outside.has(id) => return fail(format!("オフのものが残る {}", &id[..4])),
                None if outside.has(id) => {}
                None => return fail(format!("置いていない {} {}", &id[..4], live.node.name)),
                Some(row) if row.blob.as_ref().map(|b| b.hash) != live.blob.as_ref().map(|b| b.hash) => {
                    return fail(format!("中身が古い {}", &id[..4]));
                }
                Some(row) if (&row.node.parent, &row.node.name, row.node.exec) != (&live.node.parent, &live.node.name, live.node.exec) => {
                    return fail(format!("場所か印が古い {} {}", &id[..4], live.node.name));
                }
                Some(_) => {}
            }
        }
        for (id, row) in &device.rows {
            if server.get(id).and_then(There::as_live).is_none() {
                return fail(format!("消えた件の控えが残る {}", &id[..4]));
            }
            let Some(e) = inos.iter().position(|&i| i == row.spot.stat.ino) else {
                return fail(format!("フォルダにない {} {}", &id[..4], row.spot.name));
            };
            let up = row.spot.parent.as_ref().map(|p| device.rows.get(p).map(|r| r.spot.stat.ino));
            if scan[e].name.as_ref() != Some(&row.spot.name) || scan[e].up.map(|u| Some(inos[u])) != up {
                return fail(format!("置き場所が違う {} {}", &id[..4], row.spot.name));
            }
            let file = &device.fs.files[&inos[e]];
            // 時刻を変えずに書いたものは、大きさ、時刻、番号からは分からない
            let mapped = self.mapped.contains(&(d, inos[e]));
            if !mapped && row.blob.as_ref().is_some_and(|b| b.hash != hash(file.token)) {
                return fail(format!("フォルダの中身が違う {}", &id[..4]));
            }
        }
        let known: HashSet<u64> = device.rows.values().map(|r| r.spot.stat.ino).collect();
        match inos.iter().find(|i| !known.contains(i)) {
            Some(&ino) => fail(format!("控えにない {}", device.fs.path(ino))),
            None => Ok(()),
        }
    }
    fn chaos(&mut self) -> Result<(), String> {
        for _ in 0..self.rng.below(self.steps) + 5 {
            if self.toggles && self.rng.one_in(8) {
                self.toggle();
            }
            let d = self.rng.below(self.devices.len());
            match self.rng.below(10) {
                0..=4 => self.user(d),
                5 => {
                    let lost = if self.rng.one_in(3) { Some(self.rng.below(4)) } else { None };
                    self.log.push(format!("{d}: 同期 {lost:?}"));
                    self.devices[d].sync(&mut self.cloud, lost);
                }
                6 => {
                    if self.rng.one_in(2) {
                        self.devices[d].fs.busy.clear();
                        self.devices[d].fs.unread.clear();
                    }
                    if self.rng.one_in(8) {
                        self.log.push(format!("{d}: 控えをなくす"));
                        self.devices[d].rows.clear();
                    }
                    let no = self.devices[d].gate.questions.values().next().map(|q| q.no);
                    if let Some(no) = no {
                        let answer = if self.rng.one_in(2) { Answer::Allow } else { Answer::Restore };
                        self.log.push(format!("{d}: 答える {answer:?}"));
                        self.devices[d].say(&mut self.cloud, no, answer);
                    }
                }
                _ => {
                    if !self.devices[d].ready {
                        continue;
                    }
                    self.now += self.rng.below(40_000) as i64;
                    let (plan, inos, scan) = self.devices[d].think(self.now, &mut self.rng);
                    self.quiet(d, &plan, &inos, &scan)?;
                    if self.rng.one_in(6) {
                        // 決めたあと、する前に、本人が動かした
                        self.user(d);
                    }
                    let stop = if self.rng.one_in(6) { Some(self.rng.below(plan.acts.len().max(1))) } else { None };
                    let acts: Vec<_> = plan.acts.iter().filter(|a| !matches!(a, eisdrive::plan::Act::Read { .. })).map(short).collect();
                    self.log.push(format!("{d}: する（{stop:?} で落ちる） {acts:?}"));
                    self.devices[d].act(&plan, &inos, &scan, &mut self.cloud, self.now, stop);
                }
            }
        }
        Ok(())
    }
    /// 直したあとのものまで、全部
    fn after(&self, token: u64) -> HashSet<u64> {
        let mut out = HashSet::new();
        let mut left = vec![token];
        while let Some(t) = left.pop() {
            if out.insert(t) {
                left.extend(self.next.get(&t).into_iter().flatten());
            }
        }
        out
    }
    /// 読めないもの、開いているものをなくす
    fn calm(&mut self) {
        self.now += 10_000;
        for (d, ino) in std::mem::take(&mut self.mapped) {
            let now = self.now + self.devices[d].skew;
            if let Some(f) = self.devices[d].fs.files.get_mut(&ino) {
                f.ctime = now;
            }
        }
        for d in &mut self.devices {
            d.fs.busy.clear();
            d.fs.unread.clear();
        }
    }
    /// オフのまま落ち着かせて見てから、全部をオンに戻す
    fn all_on(&mut self) -> Result<(), String> {
        self.calm();
        let held: Vec<u64> =
            self.devices.iter().flat_map(|d| d.fs.files.values().filter(|f| f.sort == Sort::File).map(|f| f.token)).collect();
        settle(&mut self.devices, &mut self.cloud, &mut self.now, &mut self.rng, &mut self.log);
        for d in 0..self.devices.len() {
            self.now += 40_000;
            let (plan, inos, scan) = self.devices[d].think(self.now, &mut self.rng);
            self.quiet(d, &plan, &inos, &scan)?;
            let device = &self.devices[d];
            let server = device.server();
            let outside = Outside::of(&server, &device.rows, &device.off);
            if let Some(id) = device.rows.keys().find(|id| outside.has(id)) {
                return Err(format!("{d}: 落ち着いても、オフのものが残る {}", &id[..4]));
            }
        }
        for t in held {
            let sent = self.cloud.history.contains(&hash(t));
            if !sent && !self.devices.iter().any(|d| d.fs.files.values().any(|f| f.token == t)) {
                return Err(format!("オフのあいだに、#{t} がなくなった"));
            }
        }
        for d in &mut self.devices {
            d.off.clear();
        }
        Ok(())
    }
    fn check(&mut self) -> Result<(), String> {
        let mut known: HashSet<u64> =
            self.cloud.history.iter().map(|h| cloud_token(&eisdrive::state::Blob { file: String::new(), hash: *h, size: 0 })).collect();
        self.calm();
        for d in &mut self.devices {
            known.extend(d.fs.files.values().filter(|f| f.sort == Sort::File).map(|f| f.token));
            for op in &d.queue {
                if let Op::Put(_, v) = op {
                    known.extend(v.blob.as_ref().map(cloud_token));
                }
            }
        }
        // 前に落ち着いたあとの分も
        self.log.push("そろえる".into());
        settle(&mut self.devices, &mut self.cloud, &mut self.now, &mut self.rng, &mut self.log);
        for d in 0..self.devices.len() {
            let (plan, inos, scan) = self.devices[d].think(self.now, &mut self.rng);
            self.quiet(d, &plan, &inos, &scan)?;
        }
        let shape = self.devices[0].fs.shape();
        for (i, d) in self.devices.iter().enumerate().skip(1) {
            if d.fs.shape() != shape {
                return Err(format!("0 と {i} の形が違う\n{shape:?}\n{:?}", d.fs.shape()));
            }
        }
        let here: HashSet<u64> = shape.iter().filter(|(_, dir, ..)| !dir).map(|(_, _, t, _)| *t).collect();
        let bins: HashSet<u64> = self.devices.iter().flat_map(|d| d.bin.iter().copied()).collect();
        // オフで外した中身は、それを見ていない端末の直しが勝つと、履歴にだけ残る（docs/eisdrive.md の「弱点」）。
        // そのあと件が消されても同じ。オフを混ぜるときだけ、外した中身のうち、その件の履歴にあって、
        // 件がサーバーで生きているか、見ていない直しが上に乗った版が消された（`buried`）ものを、残っていると数える
        // （外すと決めたときに見ていたサーバーの姿と同じ中身だったことは、safe() が見ている）
        let kept: HashSet<u64> = self
            .devices
            .iter()
            .filter(|_| self.toggles)
            .flat_map(|d| &d.removed)
            .filter(|(id, t)| self.cloud.items.get(id).is_some_and(Option::is_some) || self.cloud.buried.contains(&hash(*t)))
            .filter(|(id, t)| self.cloud.versions.get(id).is_some_and(|v| v.contains(&hash(*t))))
            .map(|(_, t)| *t)
            .collect();
        for t in known {
            if !here.contains(&t) && !bins.contains(&t) && !self.cloud.history.contains(&hash(t)) {
                return Err(format!("#{t} がどこにもない"));
            }
            let after = self.after(t);
            let buried = after.iter().any(|t| bins.contains(t) && self.cloud.buried.contains(&hash(*t)));
            if after.is_disjoint(&here) && after.is_disjoint(&self.dead) && after.is_disjoint(&kept) && !buried {
                return Err(format!("#{t} も、それを直したものも、フォルダにない"));
            }
        }
        Ok(())
    }
}

fn number(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.parse().ok()
}

fn one(seed: u64, toggles: bool) -> Result<(), String> {
    let mut run = Run::new(seed);
    run.toggles = toggles;
    // 何回も直したことのあるファイルから始める。前の中身の印が、埋まっていることがある
    run.old(number("DRIVE_OLD").unwrap_or([0, 0, 0, 0, 0, 0, 3, 9][seed as usize / 2 % 8]));
    for _ in 0..2 {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run.chaos()?;
            if run.toggles {
                run.all_on()?;
            }
            run.check()
        }))
        .unwrap_or_else(|_| Err("panic".into()));
        done.map_err(|e| format!("種 {seed}: {e}\n{}", run.log.join("\n")))?;
    }
    Ok(())
}

#[test]
fn nothing_is_lost_and_all_agree() {
    many(false);
}

/// [`nothing_is_lost_and_all_agree`] に、フォルダのオフとオンを混ぜる
#[test]
fn off_folders_lose_nothing() {
    many(true);
}

fn many(toggles: bool) {
    if let Some(seed) = number("DRIVE_SEED") {
        return one(seed, toggles).unwrap_or_else(|e| panic!("{e}"));
    }
    let (from, count) = (number("DRIVE_FROM").unwrap_or(0), number("DRIVE_SEEDS").unwrap_or(3000));
    // 並列は2まで
    let half = |odd: u64| (from..from + count).filter(|s| s % 2 == odd).filter_map(|s| one(s, toggles).err()).take(10).collect::<Vec<_>>();
    let bad = std::thread::scope(|scope| {
        let other = scope.spawn(|| half(1));
        let mut bad = half(0);
        bad.extend(other.join().unwrap());
        bad
    });
    if let Some(first) = bad.iter().min_by_key(|b| b.len()) {
        panic!("{first}");
    }
}

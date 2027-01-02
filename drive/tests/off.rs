//! オフのフォルダを、端末を回して見る。docs/eisdrive.md の「選択型同期」。

mod world;

use eisdrive::Id;
use eisdrive::name::Os;
use eisdrive::off::Stage;
use eisdrive::state::Sort;
use std::collections::BTreeMap;
use world::{Cloud, Device, Rng, settle};

struct Two {
    devices: Vec<Device>,
    cloud: Cloud,
    now: i64,
    rng: Rng,
    log: Vec<String>,
}
impl Two {
    /// d/a.txt、d/e/b.txt、out.txt がそろった、2台
    fn new() -> Two {
        let devices = vec![Device::new(Os::Linux), Device::new(Os::Linux)];
        let mut two = Two { devices, cloud: Cloud::default(), now: 1_800_000_000_000, rng: Rng(1), log: vec![] };
        two.add(0, "d", Sort::Dir, 0);
        two.add(0, "d/a.txt", Sort::File, 1);
        two.add(0, "d/e", Sort::Dir, 0);
        two.add(0, "d/e/b.txt", Sort::File, 2);
        two.add(0, "out.txt", Sort::File, 3);
        two.settle();
        two
    }
    fn add(&mut self, device: usize, path: &str, sort: Sort, token: u64) {
        let fs = &mut self.devices[device].fs;
        let (up, name) = match path.rsplit_once('/') {
            Some((up, name)) => (Some(fs.find(up).unwrap()), name),
            None => (None, path),
        };
        fs.add(up, name, sort, world::token(token), self.now);
    }
    fn settle(&mut self) {
        settle(&mut self.devices, &mut self.cloud, &mut self.now, &mut self.rng, &mut self.log);
    }
    fn rename(&mut self, device: usize, from: &str, to: &str) {
        let fs = &mut self.devices[device].fs;
        let ino = fs.find(from).unwrap();
        let (up, name) = match to.rsplit_once('/') {
            Some((up, name)) => (Some(fs.find(up).unwrap()), name),
            None => (None, to),
        };
        let file = fs.files.get_mut(&ino).unwrap();
        (file.up, file.name, file.ctime) = (up, name.into(), self.now);
    }
    fn id(&self, path: &str) -> Id {
        let ino = self.devices[0].fs.find(path).unwrap();
        self.devices[0].rows.iter().find(|(_, r)| r.spot.stat.ino == ino).unwrap().0.clone()
    }
    fn off(&mut self, path: &str) -> Id {
        let id = self.id(path);
        self.devices[1].off.insert(id.clone(), Stage::Removing);
        self.settle();
        id
    }
    fn paths(&self, device: usize) -> Vec<String> {
        self.devices[device].fs.shape().into_iter().map(|s| s.0).collect()
    }
    fn alive(&self) -> BTreeMap<Id, String> {
        let server = self.devices[0].server();
        server.iter().filter_map(|(id, t)| t.as_live().map(|l| (id.clone(), l.node.name.clone()))).collect()
    }
}

#[test]
fn off_and_on_again() {
    let mut t = Two::new();
    let (all, alive) = (t.paths(0), t.alive());
    let d = t.off("d");
    assert_eq!(t.paths(1), ["out.txt"]);
    assert_eq!(t.paths(0), all);
    assert_eq!(t.alive(), alive);
    assert_eq!(t.devices[1].off[&d], Stage::Removed);
    t.devices[1].off.clear();
    t.settle();
    assert_eq!(t.paths(1), all);
    assert_eq!(t.alive(), alive);
}

#[test]
fn others_change_what_is_off() {
    let mut t = Two::new();
    let e = t.off("d/e");
    assert_eq!(t.paths(1), ["d", "d/a.txt", "out.txt"]);
    // 新しいフォルダはオン。オフの中にできたものはオフ
    t.add(0, "new", Sort::Dir, 0);
    t.add(0, "d/e/c.txt", Sort::File, 4);
    // 中へ動かすと外れ、外へ動かすと届く。名前が変わっても、オフのまま
    t.rename(0, "out.txt", "d/e/out.txt");
    t.rename(0, "d/e/b.txt", "new/b.txt");
    t.rename(0, "d/e", "d/f");
    t.settle();
    assert_eq!(t.paths(1), ["d", "d/a.txt", "new", "new/b.txt"]);
    assert_eq!(t.devices[1].off[&e], Stage::Removed);
    assert_eq!(t.alive().len(), 7);
}

#[test]
fn a_new_folder_with_the_same_name_is_another() {
    let mut t = Two::new();
    let d = t.off("d");
    t.now += 10_000;
    t.add(1, "d", Sort::Dir, 0);
    t.add(1, "d/mine.txt", Sort::File, 9);
    t.settle();
    assert_eq!(t.paths(1), ["d (2)", "d (2)/mine.txt", "out.txt"]);
    assert_eq!(t.alive()[&d], "d");
    assert!(t.paths(0).contains(&"d (2)/mine.txt".to_string()));
}

#[test]
fn an_edit_is_sent_before_leaving() {
    let mut t = Two::new();
    let ino = t.devices[1].fs.find("d/a.txt").unwrap();
    let file = t.devices[1].fs.files.get_mut(&ino).unwrap();
    (file.token, file.mtime, file.ctime) = (world::token(7), t.now + 1, t.now + 1);
    t.add(1, "d/new.txt", Sort::File, 8);
    t.off("d");
    assert_eq!(t.paths(1), ["out.txt"]);
    let shape = t.devices[0].fs.shape();
    assert!(shape.iter().any(|s| s.0 == "d/a.txt" && s.2 == 7), "{shape:?}");
    assert!(shape.iter().any(|s| s.0 == "d/new.txt" && s.2 == 8), "{shape:?}");
}

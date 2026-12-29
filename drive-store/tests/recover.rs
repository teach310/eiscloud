//! 本物の `LocalDisk` と `Writer` を、この記録で動かす。動かしたあと、控えを進める前に閉じて、
//! 開き直して続きをし、控えと記録を1つのトランザクションで片づける
#![cfg(unix)]

mod common;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use common::Temp;
use eisdrive::Hash;
use eisdrive::node::{Kind, Node};
use eisdrive::plan::Before;
use eisdrive::ports::{Bin, Disk};
use eisdrive::state::{Row, Sort, Spot, Stat};
use eisdrive_disk::local::LocalDisk;
use eisdrive_disk::write::{Did, Journal, Moves, Next, Outcome, Record, Shift, Staged, Step, Writer};
use eisdrive_store::{Area, Change, Left, Records, Store};

struct TestBin(PathBuf);

impl Bin for TestBin {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        let to = self.0.join(path.file_name().expect("名前がある"));
        fs::rename(path, &to)?;
        Ok(to)
    }
}

struct World {
    temp: Temp,
    disk: LocalDisk,
    bin: TestBin,
}

type Running<'a> = Writer<'a, LocalDisk, Records<'a>, TestBin>;

impl World {
    fn new() -> World {
        let temp = Temp::new();
        for dir in ["folder", "bin"] {
            fs::create_dir(temp.join(dir)).unwrap();
        }
        let mut disk = LocalDisk::open(&temp.join("folder")).unwrap();
        disk.quiet = 0;
        disk.prepare().unwrap();
        let bin = TestBin(temp.join("bin"));
        World { temp, disk, bin }
    }
    fn put(&self, path: &str, text: &str) {
        fs::write(self.temp.join("folder").join(path), text).unwrap();
    }
    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.temp.join("folder").join(path)).ok()
    }
    fn hash(&self, text: &str) -> Hash {
        self.put("hashing", text);
        let hash = self.disk.hash(Path::new("hashing")).unwrap().unwrap().0;
        fs::remove_file(self.temp.join("folder/hashing")).unwrap();
        hash
    }
    fn before(&self, path: &str) -> Before {
        let (sort, stat) = self.disk.stat(Path::new(path)).unwrap().unwrap();
        let hash = (sort == Sort::File).then(|| self.disk.hash(Path::new(path)).unwrap().unwrap().0);
        Before { stat, hash }
    }
    fn open(&self) -> Store {
        Store::open(&self.temp.join("state")).unwrap()
    }
    fn with<T>(&self, store: &Store, act: impl FnOnce(&mut Running) -> T) -> T {
        let mut journal = store.space(Area::Mine).journal();
        act(&mut Writer { disk: &self.disk, journal: &mut journal, bin: &self.bin })
    }
    fn staged(&self, w: &mut Running, text: &str) -> Staged {
        w.stage(&mut text.as_bytes(), self.hash(text), 1_000_000_000, false).unwrap()
    }
    /// `act` でしたあと、片づけずに閉じる。開き直して続きをし、まとめて片づける。返すのは、続きの行き先
    fn crash_after(&self, act: impl FnOnce(&mut Running) -> Outcome) -> Next {
        let store = self.open();
        let Outcome::Done(did) = self.with(&store, act) else { panic!("違っていた、と返った") };
        drop(store);
        let next = self.settle();
        // したときと、同じものが分かる
        if let Next::Done(again) = &next {
            assert_eq!(again.no, did.no);
            assert_eq!(again.old.as_ref().map(|o| &o.name), did.old.as_ref().map(|o| &o.name));
        }
        next
    }
    fn settle(&self) -> Next {
        let store = self.open();
        let space = store.space(Area::Mine);
        let recovered = self.with(&store, |w| w.recover()).unwrap();
        assert!(recovered.failed.is_empty() && recovered.cleanup.is_none());
        let [(no, record, next)] = <[_; 1]>::try_from(recovered.next).expect("記録は1つ");
        let old = match &next {
            Next::Done(Did { old, .. }) => old.clone(),
            Next::Restored(old) | Next::Redecide(old) => old.clone(),
        };
        let olds: Vec<Left> =
            old.into_iter().map(|old| Left { old, id: Some(record.note.clone()), at: 1, was: "a".into(), restore: true }).collect();
        let row = [(record.note.clone(), row(&record.note))];
        space.apply(&Change { put: &row, old: &olds, done: &[no], ..Change::default() }).unwrap();
        drop(store);
        let store = self.open();
        let space = store.space(Area::Mine);
        assert!(space.journal().open().unwrap().is_empty());
        assert!(space.rows().unwrap().contains_key(&record.note));
        assert!(olds.iter().all(|left| space.olds().unwrap().contains(left)));
        next
    }
}

fn row(name: &str) -> Row {
    let node =
        Node { kind: Kind::Dir, name: name.into(), parent: None, place: 1, content: 0, past: Vec::new(), made: 0, mtime: 0, exec: false };
    let spot = Spot { parent: None, name: name.into(), stat: Stat::default(), seen: 0 };
    Row { node, blob: None, spot, mine: false, again: false, confirmed: false, sent_at: 0, fixes: (0, 0) }
}

fn path(text: &str) -> &Path {
    Path::new(text)
}

#[test]
fn every_step_is_settled_after_reopening() {
    let world = World::new();

    // 置く
    let next = world.crash_after(|w| {
        let file = world.staged(w, "one");
        w.place("place", file, path("a.txt")).unwrap()
    });
    assert!(matches!(next, Next::Done(Did { changed: false, .. })));
    assert_eq!(world.read("a.txt").unwrap(), "one");

    // 替える。古いほうは old/ に残り、一覧に入る
    let before = world.before("a.txt");
    let next = world.crash_after(|w| {
        let file = world.staged(w, "two");
        w.replace("replace", file, path("a.txt"), before).unwrap()
    });
    let Next::Done(Did { old: Some(old), .. }) = next else { panic!("{next:?}") };
    assert_eq!(world.read("a.txt").unwrap(), "two");

    // 戻す
    let next = world.crash_after(|w| w.restore("restore", &old, path("back.txt")).unwrap());
    assert!(matches!(next, Next::Done(_)));
    assert_eq!(world.read("back.txt").unwrap(), "one");

    // 動かす
    let before = world.before("back.txt");
    let next = world.crash_after(|w| w.rename("move", path("back.txt"), path("b.txt"), before).unwrap());
    assert!(matches!(next, Next::Done(_)));
    assert_eq!(world.read("b.txt").unwrap(), "one");

    // 入れ替え
    let shift = |from: &str, to: &str| Shift { note: "swap".into(), from: from.into(), to: to.into(), before: world.before(from) };
    let mut moves = Moves::new(vec![shift("a.txt", "b.txt"), shift("b.txt", "a.txt")]);
    let next = world.crash_after(|w| w.next_move(&mut moves).unwrap().unwrap().outcome);
    assert!(matches!(next, Next::Done(Did { other: Some(_), .. })));
    assert_eq!((world.read("a.txt").unwrap(), world.read("b.txt").unwrap()), ("one".into(), "two".into()));

    // 印。開き直すと、決め直すことになる
    let before = world.before("a.txt");
    let next = world.crash_after(|w| w.set_mode("mode", path("a.txt"), true, before).unwrap());
    assert_eq!(next, Next::Redecide(None));

    // フォルダを作る
    let next = world.crash_after(|w| w.make_dir("dir", path("d")).unwrap());
    assert!(matches!(next, Next::Done(_)));

    // ゴミ箱
    let all = vec![("a.txt".into(), world.before("a.txt"))];
    let next = world.crash_after(|w| w.trash("trash", path("a.txt"), all).unwrap());
    assert!(matches!(next, Next::Done(_)));
    assert_eq!(world.read("a.txt"), None);
    assert_eq!(fs::read_to_string(world.temp.join("bin/a.txt")).unwrap(), "one");
}

/// 記録を書いただけで落ちたら、残した記録のとおりに、続きをする
#[test]
fn a_step_that_never_ran_is_done_from_the_record() {
    let world = World::new();
    let store = world.open();
    let file = world.with(&store, |w| world.staged(w, "one"));
    let record = Record { note: "place".into(), step: Step::Place { file, to: "a.txt".into() } };
    store.space(Area::Mine).journal().put(&record).unwrap();
    drop(store);
    assert!(matches!(world.settle(), Next::Done(_)));
    assert_eq!(world.read("a.txt").unwrap(), "one");
}

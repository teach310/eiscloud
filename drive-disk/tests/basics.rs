//! 1つずつの決まり：上書きしない、外に出ない、違えば触らない、読めないものは読めないと言う。

mod common;

use common::*;
use eisdrive::gate::{Health, Known, health};
use eisdrive::ports::{Disk, Part};
use eisdrive::state::Sort;
use eisdrive_disk::local::{LocalDisk, own};
use eisdrive_disk::write::{Did, Journal, KEEP_OLD, Marked, Moves, Next, Old, Outcome, Record, Removal, Step, Swept, Writer};
use std::cell::{Cell, RefCell};
use std::fs::{self, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

fn with<T>(world: &World, act: impl FnOnce(&mut Faulted) -> T) -> T {
    let control = RefCell::default();
    let book = RefCell::new(Book::default());
    let disk = Faulty { world, disk: world.disk(), control: &control };
    let mut mem = Mem { world, book: &book, control: &control };
    let bin = TestBin { world, control: &control };
    act(&mut Writer { disk: &disk, journal: &mut mem, bin: &bin })
}

fn done(outcome: Outcome) -> Did {
    match outcome {
        Outcome::Done(did) => did,
        Outcome::Differs(_) => panic!("違っていた、と返った"),
    }
}

fn staged(w: &mut Faulted, text: &str) -> eisdrive_disk::write::Staged {
    w.stage(&mut text.as_bytes(), hash(text), 1_000_000_000, false).unwrap()
}

fn path(text: &str) -> &Path {
    Path::new(text)
}

#[test]
fn nothing_is_overwritten() {
    let world = World::new();
    world.put("a.txt", "a");
    world.put("b.txt", "b");
    with(&world, |w| {
        let file = staged(w, "new");
        assert_eq!(w.place("n", file, path("a.txt")).unwrap(), Outcome::Differs(None));
        assert_eq!(w.rename("n", path("a.txt"), path("b.txt"), world.before("a.txt")).unwrap(), Outcome::Differs(None));
        assert_eq!(w.make_dir("n", path("a.txt")).unwrap(), Outcome::Differs(None));
    });
    assert_eq!((world.read("a.txt").unwrap(), world.read("b.txt").unwrap()), ("a".into(), "b".into()));
    assert!(world.files("folder/.eisdrive/new").is_empty());
}

/// 見たあとで直されたものは、動かさない
#[test]
fn a_changed_file_is_not_touched() {
    let world = World::new();
    world.put("a.txt", "a");
    world.put("d/b.txt", "b");
    let (a, d) = (world.before("a.txt"), world.all("d"));
    world.put("a.txt", "edited");
    world.put("d/c.txt", "added");
    with(&world, |w| {
        let file = staged(w, "new");
        assert_eq!(w.replace("n", file, path("a.txt"), a).unwrap(), Outcome::Differs(None));
        assert_eq!(w.rename("n", path("a.txt"), path("moved.txt"), a).unwrap(), Outcome::Differs(None));
        assert_eq!(w.trash("n", path("a.txt"), vec![("a.txt".into(), a)]).unwrap(), Outcome::Differs(None));
        // 増えたものがあるフォルダは、移さない
        assert_eq!(w.trash("n", path("d"), d).unwrap(), Outcome::Differs(None));
    });
    assert_eq!(world.read("a.txt").unwrap(), "edited");
    assert_eq!(world.read("d/c.txt").unwrap(), "added");
    assert!(world.files("bin").is_empty() && world.files("folder/.eisdrive/old").is_empty());
}

/// 大きさも時刻も戻されていても、中身が違えば触らない
#[test]
fn the_content_is_read_before_replacing() {
    let world = World::new();
    world.put("a.txt", "aaaa");
    let mut before = world.before("a.txt");
    before.hash = Some(hash("bbbb"));
    with(&world, |w| {
        let file = staged(w, "new");
        assert_eq!(w.replace("n", file, path("a.txt"), before).unwrap(), Outcome::Differs(None));
        assert_eq!(w.trash("n", path("a.txt"), vec![("a.txt".into(), before)]).unwrap(), Outcome::Differs(None));
    });
    assert_eq!(world.read("a.txt").unwrap(), "aaaa");
}

#[test]
fn nothing_outside_the_folder_is_reached() {
    let world = World::new();
    world.put("a.txt", "a");
    symlink(world.base.join("outside/decoy"), world.folder.join("link")).unwrap();
    let outside = world.files("outside");
    let disk = world.disk();
    for bad in ["../outside/secret", "/etc/hostname", "d/../../outside/secret", "./a.txt", "a.txt/", "d//a.txt", ""] {
        assert_eq!(disk.hash(path(bad)).unwrap_err().kind(), ErrorKind::InvalidInput, "{bad}");
        assert!(disk.make_dir(path(bad)).is_err(), "{bad}");
    }
    for through_link in ["link/a.txt", "link/x"] {
        assert!(disk.stat(path(through_link)).is_err(), "{through_link}");
        assert!(disk.hash(path(through_link)).is_err(), "{through_link}");
        assert!(disk.make_dir(path(through_link)).is_err(), "{through_link}");
        assert!(disk.full(path(through_link)).is_err(), "{through_link}");
        assert!(disk.rename(path("a.txt"), path(through_link)).is_err(), "{through_link}");
    }
    assert!(disk.hash(path("link")).is_err());
    // .eisdrive の中は、置き場の1つだけ。印には触れない
    for bad in [".eisdrive", ".eisdrive/id", ".EisDrive/new/x", ".eisdrive/new", ".eisdrive/new/x/y"] {
        assert!(disk.make_dir(path(bad)).is_err(), "{bad}");
        assert!(disk.rename(path("a.txt"), path(bad)).is_err(), "{bad}");
        assert!(disk.full(path(bad)).is_err(), "{bad}");
    }
    for bad in ["..", "../id", "a/b", ""] {
        assert!(disk.discard(Part::New, bad).is_err(), "{bad}");
    }
    assert_eq!(world.files("outside"), outside);
    assert_eq!(world.read("a.txt").unwrap(), "a");
}

/// 開いたあとで、そろえるフォルダが別のものに替わったら、何もしない
#[test]
fn a_replaced_folder_is_not_written() {
    let world = World::new();
    let disk = world.disk();
    fs::rename(&world.folder, world.base.join("elsewhere")).unwrap();
    assert!(!disk.root().unwrap().there);
    fs::create_dir(&world.folder).unwrap();
    let root = disk.root().unwrap();
    assert!(root.there && root.mark.is_none());
    assert!(disk.scan().is_err());
    assert!(disk.make_dir(path("x")).is_err());
    fs::remove_dir(&world.folder).unwrap();
    symlink(world.base.join("elsewhere"), &world.folder).unwrap();
    assert!(!disk.root().unwrap().there);
    assert!(disk.make_dir(path("x")).is_err());
    assert!(LocalDisk::open(&world.folder).is_err());
}

#[test]
fn the_root_mark_and_emptiness() {
    let world = World::new();
    let disk = world.disk();
    assert!(disk.root().unwrap().mark.is_none());
    fs::write(world.folder.join(".eisdrive/id"), "7 3\n").unwrap();
    fs::write(world.folder.join(".DS_Store"), "x").unwrap();
    let root = disk.root().unwrap();
    assert_eq!((root.mark, root.empty), (Some((7, 3)), true));
    let known = Known { device: root.device, ino: root.ino, mark: (7, 3), rows: false };
    assert_eq!(health(root, known), Health::Good);
    world.put("a.txt", "a");
    assert!(!disk.root().unwrap().empty);
}

#[test]
fn scan_lists_without_following_links() {
    let world = World::new();
    world.put("d/a.txt", "a");
    world.put("d/~$a.txt", "lock");
    world.put("shut/s.txt", "s");
    symlink(world.base.join("outside"), world.folder.join("link")).unwrap();
    fs::set_permissions(world.folder.join("shut"), Permissions::from_mode(0o000)).unwrap();
    let disk = world.disk();
    let scan = disk.scan().unwrap();
    let listed = disk.list(path("shut")).unwrap();
    fs::set_permissions(world.folder.join("shut"), Permissions::from_mode(0o700)).unwrap();
    let find = |name: &str| scan.iter().position(|e| e.name.as_deref() == Some(name)).unwrap();
    // .eisdrive と、リンクの先、読めないフォルダの中は、出ない
    assert_eq!(scan.len(), 5);
    assert_eq!(scan[find("link")].sort, Sort::Link);
    assert!(scan[find("shut")].unread);
    assert_eq!(listed, None);
    let a = &scan[find("a.txt")];
    assert_eq!(a.up, Some(find("d")));
    assert!(a.locked && a.calm && a.hash.is_none());
    assert_eq!(disk.hash(path("d/a.txt")).unwrap(), Some((hash("a"), a.stat)));
}

/// 鍵のファイルは一覧の並びから探すので、多くのファイルが混じっても、全部見つかる
#[test]
fn scan_finds_every_lock_file() {
    let world = World::new();
    for i in 0..40 {
        world.put(&format!("d/{i}.txt"), "a");
        world.put(&format!("d/資料{i}.txt"), "a");
    }
    for i in (0..40).step_by(2) {
        world.put(&format!("d/~${i}.txt"), "lock");
        world.put(&format!("d/.~lock.資料{i}.txt#"), "lock");
    }
    let scan = world.disk().scan().unwrap();
    for i in 0..40 {
        for name in [format!("{i}.txt"), format!("資料{i}.txt")] {
            let entry = scan.iter().find(|e| e.name.as_deref() == Some(&name)).unwrap();
            assert_eq!(entry.locked, i % 2 == 0, "{name}");
        }
    }
}

#[test]
fn a_folder_that_cannot_be_read_is_not_trashed() {
    let world = World::new();
    world.put("d/shut/s.txt", "s");
    let all = world.all("d");
    fs::set_permissions(world.folder.join("d/shut"), Permissions::from_mode(0o000)).unwrap();
    let out = with(&world, |w| w.trash("n", path("d"), all));
    fs::set_permissions(world.folder.join("d/shut"), Permissions::from_mode(0o700)).unwrap();
    assert_eq!(out.unwrap(), Outcome::Differs(None));
}

/// ゴミ箱へ移せなければ、元のまま
#[test]
fn a_full_bin_leaves_the_file() {
    let world = World::new();
    world.put("a.txt", "a");
    let before = world.before("a.txt");
    fs::remove_dir(world.base.join("bin")).unwrap();
    with(&world, |w| {
        assert!(w.trash("n", path("a.txt"), vec![("a.txt".into(), before)]).is_err());
        assert!(w.recover().unwrap().next.is_empty());
    });
    assert_eq!(world.read("a.txt").unwrap(), "a");
}

#[test]
fn a_replaced_file_keeps_its_mode() {
    let world = World::new();
    world.put("a.txt", "a");
    fs::set_permissions(world.folder.join("a.txt"), Permissions::from_mode(0o600)).unwrap();
    let before = world.before("a.txt");
    with(&world, |w| {
        let file = staged(w, "new");
        done(w.replace("n", file, path("a.txt"), before).unwrap());
    });
    assert_eq!(fs::metadata(world.folder.join("a.txt")).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn old_files_wait_and_are_kept_if_written() {
    let world = World::new();
    world.put("a.txt", "a");
    world.put("b.txt", "b");
    let (a, b) = (world.before("a.txt"), world.before("b.txt"));
    // 開いたままのアプリ
    let mut open = OpenOptions::new().append(true).open(world.folder.join("b.txt")).unwrap();
    with(&world, |w| {
        let file = staged(w, "new a");
        let did = done(w.replace("n", file, path("a.txt"), a).unwrap());
        w.finish(did.no).unwrap();
        let old_a = did.old.unwrap();
        let file = staged(w, "new b");
        let did = done(w.replace("n", file, path("b.txt"), b).unwrap());
        w.finish(did.no).unwrap();
        let old_b = did.old.unwrap();
        assert_eq!(w.sweep(&old_a, hash("a"), 1000, 1000 + KEEP_OLD - 1).unwrap(), Swept::Wait);
        // サーバーにあるのが別の中身なら、消さない
        assert_eq!(w.sweep(&old_a, hash("other"), 0, KEEP_OLD).unwrap(), Swept::Kept);
        assert_eq!(w.sweep(&old_a, hash("a"), 0, KEEP_OLD).unwrap(), Swept::Removed);
        assert_eq!(w.sweep(&old_a, hash("a"), 0, KEEP_OLD).unwrap(), Swept::Gone);
        open.write_all(b" more").unwrap();
        assert_eq!(w.sweep(&old_b, hash("b"), 0, KEEP_OLD).unwrap(), Swept::Kept);
        // 開き直しても、記録にない old/ のものは消さない
        assert!(w.recover().unwrap().next.is_empty());
        assert_eq!(fs::read_to_string(world.folder.join(old_b.path())).unwrap(), "b more");
    });
}

#[test]
fn wrong_content_is_not_staged() {
    let world = World::new();
    with(&world, |w| {
        assert!(w.stage(&mut "got".as_bytes(), hash("want"), 0, false).is_err());
        // 記録にない書きかけは、開き直すと消える
        fs::write(world.folder.join(own(Part::New, "left")), "x").unwrap();
        w.recover().unwrap();
    });
    assert!(world.files("folder/.eisdrive/new").is_empty());
}

#[test]
fn only_the_case_of_a_name_changes() {
    let world = World::new();
    world.put("a.txt", "a");
    let before = world.before("a.txt");
    with(&world, |w| assert!(!done(w.rename("n", path("a.txt"), path("A.txt"), before).unwrap()).changed));
    let names: Vec<_> = world.files("folder").into_keys().filter(|n| !n.starts_with(".eisdrive")).collect();
    assert_eq!(names, ["A.txt"]);
}

/// 写せないディスクなら None。書きかけは残さない
#[test]
fn a_clone_is_a_copy_or_nothing() {
    let world = World::new();
    world.put("a.txt", "a");
    let disk = world.disk();
    let to = own(Part::New, "copy");
    let cloned = disk.clone_file(path("a.txt"), &to).unwrap();
    assert_eq!(cloned.is_some(), world.folder.join(&to).exists());
    if cloned.is_some() {
        assert_eq!(fs::read_to_string(world.folder.join(&to)).unwrap(), "a");
    }
}

/// 入れ替える前に落ちて、`old/` の書きかけが別のものに替わった。済んだことにしない
#[test]
fn a_swap_that_did_not_happen_is_not_done() {
    let world = World::new();
    world.put("a.txt", "a");
    let before = world.before("a.txt");
    with(&world, |w| {
        let file = staged(w, "new");
        let (name, to) = (file.name.clone(), path("a.txt").to_path_buf());
        w.journal.put(&Record { note: "n".into(), step: Step::Replace { file, to, before } }).unwrap();
        w.disk.rename(&own(Part::New, &name), &own(Part::Old, &name)).unwrap();
        fs::remove_file(world.folder.join(own(Part::Old, &name))).unwrap();
        fs::write(world.folder.join(own(Part::Old, &name)), "someone").unwrap();
        let next = w.recover().unwrap().next.remove(0).2;
        let Next::Redecide(Some(old)) = next else { panic!("{next:?}") };
        assert_eq!((old.name, old.hash), (name, Some(hash("someone"))));
    });
    assert_eq!(world.read("a.txt").unwrap(), "a");
    assert_eq!(world.files("folder/.eisdrive/old").into_values().collect::<Vec<_>>(), ["someone"]);
}

/// 大文字小文字を区別しないディスクのまね：ない名前は、同じ字の名前に届く。付け替えたあとに ctime が進むのは、本物のまま
struct Loose(LocalDisk, std::path::PathBuf);

impl Loose {
    fn real(&self, p: &Path) -> std::path::PathBuf {
        let same = |name: &std::ffi::OsStr| name.eq_ignore_ascii_case(p.file_name().unwrap());
        let up = p.parent().unwrap();
        if self.1.join(p).symlink_metadata().is_ok() {
            return p.into();
        }
        let found = fs::read_dir(self.1.join(up)).into_iter().flatten().flatten().find(|e| same(&e.file_name()));
        found.map_or_else(|| p.into(), |e| up.join(e.file_name()))
    }
}

impl Disk for Loose {
    fn root(&self) -> std::io::Result<eisdrive::gate::Root> {
        self.0.root()
    }
    fn scan(&self) -> std::io::Result<eisdrive::state::Scan> {
        self.0.scan()
    }
    fn stat(&self, p: &Path) -> std::io::Result<Option<(Sort, eisdrive::state::Stat)>> {
        self.0.stat(&self.real(p))
    }
    fn list(&self, p: &Path) -> std::io::Result<Option<Vec<std::ffi::OsString>>> {
        self.0.list(p)
    }
    fn hash(&self, p: &Path) -> std::io::Result<Option<(eisdrive::Hash, eisdrive::state::Stat)>> {
        self.0.hash(&self.real(p))
    }
    fn read(&self, p: &Path) -> std::io::Result<Box<dyn std::io::Read>> {
        self.0.read(&self.real(p))
    }
    fn create(
        &self,
        p: &Path,
        from: &mut dyn std::io::Read,
        mtime: i64,
        exec: bool,
    ) -> std::io::Result<(eisdrive::Hash, eisdrive::state::Stat)> {
        self.0.create(p, from, mtime, exec)
    }
    fn keep_mode(&self, new: &Path, like: &Path, exec: bool) -> std::io::Result<()> {
        self.0.keep_mode(new, like, exec)
    }
    fn set_aside(&self, path: &Path, old: &Path) -> std::io::Result<()> {
        self.0.set_aside(&self.real(path), old)
    }
    fn remove_empty_dir(&self, path: &Path) -> std::io::Result<()> {
        self.0.remove_empty_dir(&self.real(path))
    }
    fn make_dir(&self, p: &Path) -> std::io::Result<eisdrive::state::Stat> {
        self.0.make_dir(p)
    }
    fn discard(&self, part: Part, name: &str) -> std::io::Result<()> {
        self.0.discard(part, name)
    }
    fn sync(&self, p: &Path) -> std::io::Result<()> {
        self.0.sync(p)
    }
    fn full(&self, p: &Path) -> std::io::Result<std::path::PathBuf> {
        self.0.full(p)
    }
    fn place(&self, new: &Path, to: &Path) -> std::io::Result<eisdrive::state::Stat> {
        self.0.place(new, to)
    }
    fn swap(&self, new: &Path, to: &Path) -> std::io::Result<eisdrive::state::Stat> {
        self.0.swap(new, to)
    }
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<eisdrive::state::Stat> {
        self.0.rename(from, to)
    }
    fn clone_file(&self, from: &Path, to: &Path) -> std::io::Result<Option<eisdrive::state::Stat>> {
        self.0.clone_file(from, to)
    }
    fn prepare(&self) -> std::io::Result<()> {
        self.0.prepare()
    }
    fn put_mark(&self, new: &Path) -> std::io::Result<()> {
        self.0.put_mark(new)
    }
    fn set_exec(&self, p: &Path, ino: u64, hash: eisdrive::Hash, exec: bool) -> std::io::Result<Option<eisdrive::state::Stat>> {
        self.0.set_exec(p, ino, hash, exec)
    }
    fn exchange(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.0.exchange(a, b)
    }
}

/// 名前を変えた直後に落ちた。元の名前でも同じファイルに届くディスクでも、済んだと分かる
#[test]
fn a_case_only_rename_is_done_on_a_loose_disk() {
    for renamed in [true, false] {
        let world = World::new();
        world.put("a.txt", "a");
        let before = world.before("a.txt");
        let control = RefCell::default();
        let book = RefCell::new(Book::default());
        let disk = Loose(world.disk(), world.folder.clone());
        let mut mem = Mem { world: &world, book: &book, control: &control };
        let bin = TestBin { world: &world, control: &control };
        let mut w = Writer { disk: &disk, journal: &mut mem, bin: &bin };
        let step = Step::Move { from: "a.txt".into(), to: "A.txt".into(), before };
        w.journal.put(&Record { note: "n".into(), step }).unwrap();
        if renamed {
            std::thread::sleep(std::time::Duration::from_millis(20));
            w.disk.rename(path("a.txt"), path("A.txt")).unwrap();
        }
        let next = w.recover().unwrap().next.remove(0).2;
        assert!(matches!(next, Next::Done(Did { changed: false, .. })), "renamed={renamed}: {next:?}");
        assert!(world.files("folder").contains_key("A.txt"), "renamed={renamed}");
    }
}

/// 本人のものの一覧（`.eisdrive/` の外）
fn listing(world: &World) -> Vec<(String, String)> {
    world.files("folder").into_iter().filter(|(n, _)| !n.starts_with(".eisdrive")).collect()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

fn run_all(w: &mut Faulted, moves: &mut Moves) -> Told {
    let mut told = Told::default();
    run_moves(w, &mut told, moves).unwrap();
    told
}

/// 見たあとで直されたものは、入れ替えない。関わらないものは、そのまま動かす
#[test]
fn a_changed_file_is_not_swapped() {
    let world = World::new();
    world.put("a.txt", "a");
    world.put("b.txt", "b");
    world.put("c.txt", "c");
    let mut moves = world.moves(&[("a.txt", "b.txt"), ("b.txt", "a.txt"), ("c.txt", "d.txt")]);
    world.put("b.txt", "edited");
    with(&world, |w| {
        run_all(w, &mut moves);
        assert!(w.journal.open().unwrap().is_empty());
    });
    let mut stuck = moves.stuck().to_vec();
    stuck.sort();
    assert_eq!(stuck, [0, 1]);
    assert_eq!(listing(&world), pairs(&[("a.txt", "a"), ("b.txt", "edited"), ("d.txt", "c")]));
}

/// 行き先に、動かないものがあれば、待っている全部をそのままにする
#[test]
fn a_chain_into_something_that_stays_does_nothing() {
    let world = World::new();
    for name in ["a", "b", "c"] {
        world.put(name, name);
    }
    let mut moves = world.moves(&[("a", "b"), ("b", "c")]);
    with(&world, |w| assert!(run_all(w, &mut moves).done.is_empty()));
    assert_eq!(moves.stuck(), [0, 1]);
    assert_eq!(listing(&world), pairs(&[("a", "a"), ("b", "b"), ("c", "c")]));
}

/// 一緒に動くはずのフォルダを本人が替えていたら、同じ名前の別のフォルダへは入れない
#[test]
fn nothing_moves_into_a_folder_that_was_replaced() {
    let world = World::new();
    world.put("d/s", "s");
    world.put("x", "x");
    let mut moves = world.moves(&[("d", "e"), ("x", "e/x")]);
    fs::rename(world.folder.join("d"), world.folder.join("away")).unwrap();
    world.put("d/other", "o");
    with(&world, |w| assert!(run_all(w, &mut moves).done.is_empty()));
    assert_eq!(moves.stuck().len(), 2);
    assert_eq!(world.read("x").unwrap(), "x");
}

/// 親が動けず、行き先に着いていない子も、できなかったものに入る
#[test]
fn a_child_of_a_stuck_folder_is_stuck() {
    for child in ["e/s", "e/t"] {
        let world = World::new();
        world.put("d/s", "s");
        world.put("e", "stays");
        let mut moves = world.moves(&[("d", "e"), ("d/s", child)]);
        with(&world, |w| {
            run_all(w, &mut moves);
            // もう一度呼んでも、増えない
            assert!(w.next_move(&mut moves).unwrap().is_none());
        });
        let mut stuck = moves.stuck().to_vec();
        stuck.sort();
        assert_eq!(stuck, [0, 1], "{child}");
        assert_eq!(world.read("e").unwrap(), "stays");
        assert_eq!(world.read(&child.replace("e/", "d/")).unwrap(), "s");
    }
}

/// 親が動けたら、子は、できなかったものに入らない
#[test]
fn a_child_of_a_moved_folder_is_not_stuck() {
    for child in ["e/s", "e/t"] {
        let world = World::new();
        world.put("d/s", "s");
        let mut moves = world.moves(&[("d", "e"), ("d/s", child)]);
        with(&world, |w| {
            run_all(w, &mut moves);
            assert!(w.next_move(&mut moves).unwrap().is_none());
        });
        assert!(moves.stuck().is_empty(), "{child}");
        assert_eq!(world.read(child).unwrap(), "s");
    }
}

/// 子が親の名前になり、親がその子の場所に入る形は、仮の名前なしではできない。何もせずに返す
#[test]
fn a_parent_and_child_trading_places_is_left_alone() {
    let world = World::new();
    world.put("a/a/f", "f");
    let mut moves = world.moves(&[("a/a", "a"), ("a", "a/a")]);
    with(&world, |w| assert!(run_all(w, &mut moves).done.is_empty()));
    assert_eq!(moves.stuck(), [0, 1]);
    assert_eq!(world.read("a/a/f").unwrap(), "f");
}

/// 大文字小文字を変えながら入れ替える。区別しないディスクでも
#[test]
fn a_swap_that_also_changes_the_case() {
    for loose in [false, true] {
        let world = World::new();
        world.put("a.txt", "a");
        world.put("b.txt", "b");
        let mut moves = world.moves(&[("a.txt", "B.txt"), ("b.txt", "A.txt")]);
        if loose {
            let control = RefCell::default();
            let book = RefCell::new(Book::default());
            let disk = Loose(world.disk(), world.folder.clone());
            let mut mem = Mem { world: &world, book: &book, control: &control };
            let bin = TestBin { world: &world, control: &control };
            let mut w = Writer { disk: &disk, journal: &mut mem, bin: &bin };
            while let Some(turn) = w.next_move(&mut moves).unwrap() {
                let Outcome::Done(did) = turn.outcome else { panic!("{turn:?}") };
                w.finish(did.no).unwrap();
            }
        } else {
            with(&world, |w| run_all(w, &mut moves));
        }
        assert!(moves.stuck().is_empty(), "loose={loose}");
        assert_eq!(listing(&world), pairs(&[("A.txt", "b"), ("B.txt", "a")]), "loose={loose}");
    }
}

/// 同じファイルを指す2つの名前（ハードリンク）は、入れ替えても何も起きないので、しない
#[test]
fn hard_links() {
    let world = World::new();
    world.put("a", "same");
    fs::hard_link(world.folder.join("a"), world.folder.join("b")).unwrap();
    let mut moves = world.moves(&[("a", "b"), ("b", "a")]);
    with(&world, |w| assert!(run_all(w, &mut moves).done.is_empty()));
    assert_eq!(moves.stuck().len(), 2);
    let before = world.before("a");
    with(&world, |w| {
        let file = staged(w, "new");
        let did = done(w.replace("n", file, path("a"), before).unwrap());
        // もう1つの名前の中身は、変わらない
        assert_eq!(fs::read_to_string(world.folder.join(did.old.unwrap().path())).unwrap(), "same");
        w.finish(did.no).unwrap();
    });
    assert_eq!((world.read("a").unwrap(), world.read("b").unwrap()), ("new".into(), "same".into()));
    let before = world.before("b");
    with(&world, |w| done(w.trash("n", path("b"), vec![("b".into(), before)]).unwrap()));
    assert!(world.files("bin").into_values().any(|text| text == "same"));
}

/// UTF-8 でない名前も、そのまま扱う。Mac のディスクは、こういう名前を作れない
#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let world = World::new();
    let (x, y, z) = (OsStr::from_bytes(b"x\xff"), OsStr::from_bytes(b"y\xfe"), OsStr::from_bytes(b"z\xfd"));
    let (x, y, z) = (Path::new(x), Path::new(y), Path::new(z));
    fs::write(world.folder.join(x), "x").unwrap();
    fs::write(world.folder.join(y), "y").unwrap();
    assert!(world.disk().scan().unwrap().iter().all(|e| e.name.is_none()));
    let before = |p: &Path| {
        let disk = world.disk();
        let (hash, stat) = disk.hash(p).unwrap().unwrap();
        eisdrive::plan::Before { stat, hash: Some(hash) }
    };
    let read = |p: &Path| fs::read_to_string(world.folder.join(p)).unwrap();
    let shift =
        |from: &Path, to: &Path| eisdrive_disk::write::Shift { note: "n".into(), from: from.into(), to: to.into(), before: before(from) };
    let mut moves = Moves::new(vec![shift(x, y), shift(y, x)]);
    with(&world, |w| run_all(w, &mut moves));
    assert_eq!((read(x), read(y)), ("y".into(), "x".into()));
    let mut moves = Moves::new(vec![shift(x, z)]);
    with(&world, |w| run_all(w, &mut moves));
    assert_eq!(read(z), "y");
    let all = vec![(z.to_path_buf(), before(z))];
    with(&world, |w| done(w.trash("n", z, all).unwrap()));
    assert!(!world.folder.join(z).exists());
}

#[test]
fn only_the_exec_bit_changes() {
    let world = World::new();
    world.put("a", "a");
    fs::set_permissions(world.folder.join("a"), Permissions::from_mode(0o640)).unwrap();
    let mode = || fs::metadata(world.folder.join("a")).unwrap().permissions().mode() & 0o777;
    with(&world, |w| {
        let before = world.before("a");
        done(w.set_mode("n", path("a"), true, before).unwrap());
        assert_eq!(mode(), 0o750);
        done(w.set_mode("n", path("a"), false, world.before("a")).unwrap());
        assert_eq!(mode(), 0o640);
        // 中身が違う、番号が違う、リンクに替わった
        let mut other = world.before("a");
        other.hash = Some(hash("b"));
        assert_eq!(w.set_mode("n", path("a"), true, other).unwrap(), Outcome::Differs(None));
        let mut other = world.before("a");
        other.stat.ino += 1;
        assert_eq!(w.set_mode("n", path("a"), true, other).unwrap(), Outcome::Differs(None));
        let before = world.before("a");
        fs::rename(world.folder.join("a"), world.folder.join("real")).unwrap();
        symlink("real", world.folder.join("a")).unwrap();
        assert_eq!(w.set_mode("n", path("a"), true, before).unwrap(), Outcome::Differs(None));
    });
    assert_eq!(fs::metadata(world.folder.join("real")).unwrap().permissions().mode() & 0o777, 0o640);
}

#[test]
fn an_old_file_comes_back_without_overwriting() {
    let world = World::new();
    world.put("a", "a");
    world.put("taken", "t");
    let before = world.before("a");
    with(&world, |w| {
        let file = staged(w, "new");
        let did = done(w.replace("n", file, path("a"), before).unwrap());
        w.finish(did.no).unwrap();
        let old: Old = did.old.unwrap();
        assert_eq!(w.restore("n", &old, path("taken")).unwrap(), Outcome::Differs(None));
        assert_eq!(w.restore("n", &old, path("no/such")).unwrap(), Outcome::Differs(None));
        assert_eq!(fs::read_to_string(world.folder.join(old.path())).unwrap(), "a");
        let back = done(w.restore("n", &old, path("back")).unwrap());
        assert!(!back.changed);
        w.finish(back.no).unwrap();
        assert_eq!(w.restore("n", &old, path("again")).unwrap(), Outcome::Differs(None));
    });
    assert_eq!(listing(&world), pairs(&[("a", "new"), ("back", "a"), ("taken", "t")]));
}

#[test]
fn the_mark_is_written_only_for_this_device() {
    let world = World::new();
    let id = world.folder.join(".eisdrive/id");
    let read = || fs::read_to_string(&id).ok();
    // はじめてのフォルダ
    fs::remove_dir_all(world.folder.join(".eisdrive")).unwrap();
    with(&world, |w| {
        assert_eq!(w.mark(7, 1).unwrap(), Marked::Written);
        assert_eq!(world.disk().root().unwrap().mark, Some((7, 1)));
        assert_eq!(w.mark(7, 2).unwrap(), Marked::Written);
        assert_eq!(w.mark(8, 3).unwrap(), Marked::Other(Some(7)));
        assert_eq!(read().unwrap(), "7 2\n");
        fs::write(&id, "???").unwrap();
        assert_eq!(w.mark(7, 3).unwrap(), Marked::Other(None));
        assert_eq!(read().unwrap(), "???");
        // 印がなくて、`old/` に何かある
        fs::remove_file(&id).unwrap();
        fs::write(world.folder.join(".eisdrive/old/x"), "x").unwrap();
        assert_eq!(w.mark(7, 3).unwrap(), Marked::Other(None));
        assert_eq!(read(), None);
    });
    // `.eisdrive` がフォルダでない
    fs::remove_dir_all(world.folder.join(".eisdrive")).unwrap();
    fs::write(world.folder.join(".eisdrive"), "file").unwrap();
    with(&world, |w| assert_eq!(w.mark(7, 1).unwrap(), Marked::Other(None)));
    assert_eq!(world.read(".eisdrive").unwrap(), "file");
}

#[test]
fn new_files_are_private() {
    let world = World::new();
    with(&world, |w| {
        for (name, exec) in [("plain", false), ("run", true)] {
            let file = w.stage(&mut "x".as_bytes(), hash("x"), 0, exec).unwrap();
            let did = done(w.place("n", file, path(name)).unwrap());
            w.finish(did.no).unwrap();
        }
    });
    let mode = |n: &str| fs::metadata(world.folder.join(n)).unwrap().mode() & 0o777;
    assert_eq!((mode("plain"), mode("run")), (0o600, 0o700));
}

/// 同じ名前がもうあれば、作らずに失敗し、あるものは消さない。途中で読めなくなれば、作ったものを消す
#[test]
fn a_failed_create_removes_only_its_own_file() {
    struct Broken;
    impl std::io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(ErrorKind::ConnectionReset.into())
        }
    }
    let world = World::new();
    let disk = world.disk();
    let to = own(Part::New, "one");
    disk.create(&to, &mut "first".as_bytes(), 0, false).unwrap();
    assert!(disk.create(&to, &mut "second".as_bytes(), 0, false).is_err());
    assert!(disk.create(&own(Part::New, "two"), &mut Broken, 0, false).is_err());
    assert_eq!(world.files("folder/.eisdrive/new").into_iter().collect::<Vec<_>>(), pairs(&[("one", "first")]));
}

/// 1つの記録がエラーになっても、残りに進む。エラーになった記録の書きかけは、残す
#[test]
fn recovery_goes_on_after_a_failing_record() {
    let world = World::new();
    with(&world, |w| {
        let bad = staged(w, "bad");
        let good = staged(w, "good");
        let kept = bad.name.clone();
        w.journal.put(&Record { note: "1".into(), step: Step::Place { file: bad, to: ".eisdrive/x".into() } }).unwrap();
        w.journal.put(&Record { note: "2".into(), step: Step::Place { file: good, to: "good".into() } }).unwrap();
        fs::write(world.folder.join(own(Part::New, "stray")), "s").unwrap();
        let out = w.recover().unwrap();
        assert_eq!(out.failed.iter().map(|f| f.1.note.as_str()).collect::<Vec<_>>(), ["1"]);
        assert!(matches!(out.next[..], [(_, _, Next::Done(_))]), "{:?}", out.next);
        assert!(out.cleanup.is_none());
        assert_eq!(world.files("folder/.eisdrive/new").into_keys().collect::<Vec<_>>(), [kept]);
    });
    assert_eq!(world.read("good").unwrap(), "good");
}

/// 深いフォルダでも、一覧とゴミ箱の確認で落ちない。小さいスタックで回す。
/// 600段の道は約1200バイトで、macOS が1回に受け取る上限（1024バイト）を超える
#[test]
fn a_deep_tree() {
    let run = || {
        let world = World::new();
        let paths = world.put_deep("top", 600);
        world.put("top/z/g", "g");
        let scan = world.disk().scan().unwrap();
        assert_eq!(scan.len(), 604);
        assert!(scan.iter().all(|e| !e.unread));
        // `all` を作るのは、試験の側で深さの分だけかかるので、道を1つずつ見る
        let all = paths.iter().map(String::as_str).chain(["top/z", "top/z/g"]).map(|p| (p.into(), world.before(p))).collect();
        with(&world, |w| done(w.trash("n", path("top"), all).unwrap()));
        assert!(!world.folder.join("top").exists());

        // 深い所のものそのものを移すと、道の全体を渡す。OS が受け取れなければエラーで、元の場所に残る
        let paths = world.put_deep("long", 600);
        let file = Path::new(paths.last().unwrap());
        let before = world.before(paths.last().unwrap());
        let book = with(&world, |w| {
            match w.trash("n", file, vec![(file.into(), before)]) {
                Ok(out) => {
                    let at = done(out).trashed.unwrap();
                    assert_eq!(fs::read_to_string(at).unwrap(), "f");
                    assert_eq!(w.disk.stat(file).unwrap(), None);
                }
                Err(_) => assert_eq!(w.disk.hash(file).unwrap().unwrap().0, hash("f")),
            }
            w.journal.open().unwrap().len()
        });
        // 移せなかった記録は残さない（移せた記録は、呼ぶ側が消すまで残る）
        assert_eq!(book, usize::from(world.disk().stat(file).unwrap().is_none()));
    };
    std::thread::Builder::new().stack_size(192 << 10).spawn(run).unwrap().join().unwrap();
}

/// 手の中の割り込み（付け替えと、姿の取り直しの間）を入れて、呼ぶ
fn with_inside<T>(world: &World, inside: impl FnOnce(&World) + 'static, act: impl FnOnce(&mut Faulted) -> T) -> T {
    let control = RefCell::new(Control { inside: Some(Box::new(inside)), ..Control::default() });
    let book = RefCell::new(Book::default());
    let disk = Faulty { world, disk: world.disk(), control: &control };
    let mut mem = Mem { world, book: &book, control: &control };
    let bin = TestBin { world, control: &control };
    let out = act(&mut Writer { disk: &disk, journal: &mut mem, bin: &bin });
    assert!(control.borrow().inside.is_none(), "割り込んでいない");
    out
}

/// 本人が、別名で書いて置き換える（番号が替わる）
fn swapped_out(world: &World, at: &str, text: &str) {
    world.put("temp", text);
    fs::rename(world.folder.join("temp"), world.folder.join(at)).unwrap();
}

/// 本人が、大きさも更新時刻も変えずに、その場で直す
fn edited_quietly(world: &World, at: &str, text: &str) {
    let path = world.folder.join(at);
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    let mut file = OpenOptions::new().write(true).open(&path).unwrap();
    assert_eq!(file.metadata().unwrap().len(), text.len() as u64);
    file.write_all(text.as_bytes()).unwrap();
    file.set_modified(time).unwrap();
}

#[test]
fn a_file_replaced_right_after_placing_is_changed() {
    let other: [fn(&World); 2] = [|w| swapped_out(w, "a", "mine"), |w| w.put("a", "mine, edited")];
    for meddle in other {
        let world = World::new();
        let did = with_inside(&world, meddle, |w| {
            let file = staged(w, "new");
            done(w.place("n", file, path("a")).unwrap())
        });
        assert!(did.changed);
        assert_eq!(did.stat.unwrap().ino, world.before("a").stat.ino);
    }
}

#[test]
fn a_folder_replaced_right_after_making() {
    let make = |meddle: fn(&World)| {
        let world = World::new();
        let out = with_inside(&world, meddle, |w| {
            let out = w.make_dir("n", path("d")).unwrap();
            // しなかったときは、記録も消える
            assert_eq!(w.journal.open().unwrap().is_empty(), matches!(out, Outcome::Differs(None)));
            out
        });
        (world, out)
    };
    let (world, out) = make(|w| {
        fs::remove_dir(w.folder.join("d")).unwrap();
        w.put("d", "mine");
    });
    assert_eq!(out, Outcome::Differs(None));
    assert_eq!(world.read("d").unwrap(), "mine");
    let (_world, out) = make(|w| fs::remove_dir(w.folder.join("d")).unwrap());
    assert_eq!(out, Outcome::Differs(None));
    // 別のフォルダに替わっていたら、開き直したときと同じく、受け入れる
    let (world, out) = make(|w| {
        w.mkdir("other");
        fs::remove_dir(w.folder.join("d")).unwrap();
        fs::rename(w.folder.join("other"), w.folder.join("d")).unwrap();
    });
    assert_eq!(done(out).stat.unwrap().ino, world.before("d").stat.ino);
}

/// 置いたあと、記録を消す前に落ちて、開き直す前に本人が直した、替えた。「置く」
#[test]
fn a_placed_file_touched_before_recovery() {
    for replaced in [false, true] {
        let world = World::new();
        with(&world, |w| {
            let file = staged(w, "new");
            done(w.place("n", file, path("a")).unwrap());
            if replaced {
                swapped_out(&world, "a", "own");
            } else {
                edited_quietly(&world, "a", "own");
            }
            let next = w.recover().unwrap().next.remove(0).2;
            if replaced {
                // 番号が使い回されると、「済んでいて、違う」になる
                assert!(matches!(next, Next::Redecide(None) | Next::Done(Did { changed: true, .. })), "{next:?}");
            } else {
                assert!(matches!(next, Next::Done(Did { changed: true, stat: Some(_), .. })), "{next:?}");
            }
        });
        assert_eq!(world.read("a").unwrap(), "own");
    }
}

/// 同じく「替える」。`old/` のものが残っていても、片づいていても
#[test]
fn a_replacing_file_touched_before_recovery() {
    for (replaced, swept) in [(false, false), (false, true), (true, false), (true, true)] {
        let world = World::new();
        world.put("a", "a");
        let before = world.before("a");
        with(&world, |w| {
            let file = staged(w, "new");
            let did = done(w.replace("n", file, path("a"), before).unwrap());
            if swept {
                fs::remove_file(world.folder.join(did.old.unwrap().path())).unwrap();
            }
            if replaced {
                swapped_out(&world, "a", "own");
            } else {
                edited_quietly(&world, "a", "own");
            }
            let next = w.recover().unwrap().next.remove(0).2;
            let case = format!("replaced={replaced} swept={swept}: {next:?}");
            match next {
                // 片づいていると、替えられたものが書いたものかは分からないので、決め直し
                Next::Redecide(None) => assert!(replaced && swept, "{case}"),
                Next::Done(did) if swept => assert!(did.changed && did.stat.is_some(), "{case}"),
                // `changed` は、出てきた古いほうのこと。置いたほうは、姿を返さない
                Next::Done(did) => assert!(!did.changed && did.stat.is_none(), "{case}"),
                _ => panic!("{case}"),
            }
        });
        assert_eq!(world.read("a").unwrap(), "own");
    }
}

/// 入れ替えた直後、姿を見る前に本人が替えた。置いたものの姿は返さない
#[test]
fn a_file_replaced_right_after_swapping_has_no_stat() {
    // まず手の並びを調べる
    let run = |meddle: Vec<(usize, Meddle, String)>| {
        let world = World::new();
        world.put("a", "a");
        let before = world.before("a");
        let control = RefCell::new(Control { meddle, ..Control::default() });
        let book = RefCell::new(Book::default());
        let disk = Faulty { world: &world, disk: world.disk(), control: &control };
        let mut mem = Mem { world: &world, book: &book, control: &control };
        let bin = TestBin { world: &world, control: &control };
        let mut w = Writer { disk: &disk, journal: &mut mem, bin: &bin };
        let file = staged(&mut w, "new");
        let did = done(w.replace("n", file, path("a"), before).unwrap());
        (did, control.into_inner().steps)
    };
    let (did, steps) = run(Vec::new());
    assert!(did.stat.is_some());
    let after = steps.iter().position(|s| *s == "swap").unwrap() + 1;
    for kind in [Meddle::AtomicSave, Meddle::Edit] {
        let (did, _) = run(vec![(after, kind, "a".into())]);
        assert!(did.stat.is_none() && !did.changed, "{kind:?}: {did:?}");
    }
}

#[test]
fn what_an_open_app_writes_after_setting_aside_is_kept() {
    let world = World::new();
    world.put("d/a.txt", "a0");
    let before = world.before("d/a.txt");
    let mut open = fs::OpenOptions::new().write(true).open(world.folder.join("d/a.txt")).unwrap();
    let old = with(&world, |w| done(w.set_aside("n", path("d/a.txt"), before, || Ok(())).unwrap()).old.unwrap());
    assert_eq!(world.read("d/a.txt"), None);
    std::io::Write::write_all(&mut open, b"later").unwrap();
    assert!(matches!(with(&world, |w| w.sweep(&old, hash("a0"), 0, KEEP_OLD).unwrap()), Swept::Kept));
    assert!(world.contents().contains("later"));
}

#[test]
fn a_folder_is_removed_only_when_nothing_of_the_user_is_left() {
    let world = World::new();
    let remove = |world: &World, forgot: &Cell<bool>| {
        let ino = world.before("d").stat.ino;
        with(world, |w| {
            w.remove_folder("n", path("d"), ino, || {
                forgot.set(true);
                Ok(())
            })
            .unwrap()
        })
    };
    // 送らない名前でないファイル、送らない名前のフォルダ、リンクがあれば、何も触らない
    for other in ["d/a.txt", "d/.DS_Store/x", "d/desktop.ini"] {
        world.put("d/Thumbs.db", "junk");
        if other == "d/desktop.ini" {
            std::os::unix::fs::symlink(world.base.join("outside/secret"), world.folder.join(other)).unwrap();
        } else {
            world.put(other, "x");
        }
        let forgot = Cell::new(false);
        assert!(matches!(remove(&world, &forgot), Removal::Differs), "{other}");
        assert!(!forgot.get() && world.read("d/Thumbs.db").is_some(), "{other}");
        fs::remove_dir_all(world.folder.join("d")).unwrap();
    }
    world.put("d/Thumbs.db", "junk");
    let forgot = Cell::new(false);
    assert!(matches!(remove(&world, &forgot), Removal::Removed));
    assert!(forgot.get() && !world.folder.join("d").exists());
    assert!(world.files("folder/.eisdrive/old").is_empty());
}

/// そろえるフォルダ自身と `.eisdrive` は、どの口からも消せない
#[test]
fn the_root_and_own_folder_cannot_be_removed() {
    let world = World::new();
    let disk = world.disk();
    for at in ["", ".eisdrive", ".eisdrive/new", ".eisdrive/old", "..", "/"] {
        assert!(disk.remove_empty_dir(path(at)).is_err(), "{at}");
        assert!(disk.set_aside(path(at), path(".eisdrive/old/x")).is_err(), "{at}");
    }
    world.put("a", "a");
    assert!(disk.set_aside(path("a"), path(".eisdrive/new/x")).is_err());
    assert!(world.folder.join(".eisdrive/new").is_dir());
}

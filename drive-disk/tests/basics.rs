//! 1つずつの決まり：上書きしない、外に出ない、違えば触らない、読めないものは読めないと言う。

mod common;

use common::*;
use eisdrive::gate::{Health, Known, health};
use eisdrive::ports::{Disk, Part};
use eisdrive::state::Sort;
use eisdrive_disk::local::{LocalDisk, own};
use eisdrive_disk::write::{Did, Journal, KEEP_OLD, Next, Outcome, Record, Step, Swept, Writer};
use std::cell::RefCell;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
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
        assert!(w.recover().unwrap().is_empty());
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
        assert!(w.recover().unwrap().is_empty());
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
        let next = w.recover().unwrap().remove(0).2;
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
        let next = w.recover().unwrap().remove(0).2;
        assert!(matches!(next, Next::Done(Did { changed: false, .. })), "renamed={renamed}: {next:?}");
        assert!(world.files("folder").contains_key("A.txt"), "renamed={renamed}");
    }
}

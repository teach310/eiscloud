//! 試験の土台。本物の一時フォルダの上で、n 番目の手に「落ちる」と「本人の割り込み」を入れる。
//!
//! 中身は1つずつ違う印にする。印がどこに残っているかを、`outside/`（フォルダの外）も含めて数える。
#![allow(dead_code)]

use eisdrive::Hash;
use eisdrive::gate::Root;
use eisdrive::plan::Before;
use eisdrive::ports::{Bin, Disk, Part};
use eisdrive::state::{Scan, Sort, Stat};
use eisdrive_disk::local::LocalDisk;
use eisdrive_disk::write::{Did, Journal, Moves, Next, Old, Outcome, Record, Shift, Staged, Step, Writer};
use rustix::fs::{CWD, Mode, OFlags, mkdirat, openat};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// 試験の中身は 4MB より小さいので、区切りは1つだけ。大きいものは `tests/hash.rs` で見る
pub fn hash(text: &str) -> Hash {
    let part: String = if text.is_empty() { String::new() } else { Sha256::digest(text).iter().map(|b| format!("{b:02x}")).collect() };
    Sha256::digest(part).into()
}

/// 一時フォルダ。`folder/` がそろえるフォルダ、`bin/` がゴミ箱、`outside/` は触ってはいけない所
pub struct World {
    pub base: PathBuf,
    pub folder: PathBuf,
    made: Cell<u32>,
    /// 記録した「替える」の、書きかけの名前
    spare: RefCell<Option<String>>,
}

impl Drop for World {
    fn drop(&mut self) {
        // `std::fs::remove_dir_all` は、1段ごとに再帰して開いたままにするので、深いと残る（macOS は開ける数が少ない）
        let _ = std::process::Command::new("rm").arg("-rf").arg(&self.base).status();
    }
}

fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, String>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = format!("{rel}{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            out.insert(format!("{name}/"), String::new());
            walk(&entry.path(), &format!("{name}/"), out);
        } else if kind.is_symlink() {
            out.insert(name, "→".into());
        } else {
            out.insert(name, fs::read_to_string(entry.path()).unwrap());
        }
    }
}

impl World {
    pub fn new() -> World {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).unwrap();
        let base = std::env::temp_dir().join(format!("eisdrive-disk-{:x}", u64::from_le_bytes(bytes)));
        let folder = base.join("folder");
        for dir in ["folder", "bin", "outside/decoy"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        fs::write(base.join("outside/secret"), "secret").unwrap();
        for name in ["a.txt", "b.txt", "new.txt", "keep.txt"] {
            fs::write(base.join("outside/decoy").join(name), format!("decoy-{name}")).unwrap();
        }
        let world = World { base, folder, made: Cell::new(0), spare: RefCell::default() };
        world.disk().prepare().unwrap();
        world
    }
    pub fn disk(&self) -> LocalDisk {
        let mut disk = LocalDisk::open(&self.folder).unwrap();
        disk.quiet = 0;
        disk
    }
    pub fn put(&self, path: &str, text: &str) {
        let path = self.folder.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    /// `top/d/d/…/f` を、1段ずつ相対で作る。道の全体が、OS が1回に受け取る上限を超えてもよいように。
    /// 中身も `f`。返すのは、`top` からファイルまでの、相対の道の全部
    pub fn put_deep(&self, top: &str, levels: usize) -> Vec<String> {
        let dir = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        self.mkdir(top);
        let mut at = openat(CWD, self.folder.join(top), dir, Mode::empty()).unwrap();
        let mut paths = vec![top.to_string()];
        for _ in 0..levels {
            mkdirat(&at, "d", Mode::RWXU).unwrap();
            at = openat(&at, "d", dir, Mode::empty()).unwrap();
            paths.push(format!("{}/d", paths.last().unwrap()));
        }
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let file = openat(&at, "f", flags, Mode::RUSR | Mode::WUSR).unwrap();
        fs::File::from(file).write_all(b"f").unwrap();
        paths.push(format!("{}/f", paths.last().unwrap()));
        paths
    }
    pub fn mkdir(&self, path: &str) {
        fs::create_dir_all(self.folder.join(path)).unwrap();
    }
    pub fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.folder.join(path)).ok()
    }
    pub fn before(&self, path: &str) -> Before {
        let disk = self.disk();
        let (sort, stat) = disk.stat(Path::new(path)).unwrap().unwrap();
        let hash = (sort == Sort::File).then(|| disk.hash(Path::new(path)).unwrap().unwrap().0);
        Before { stat, hash }
    }
    /// `path` と、その中の全部の、いまの姿
    pub fn all(&self, path: &str) -> Vec<(PathBuf, Before)> {
        let mut out = vec![(PathBuf::from(path), self.before(path))];
        if self.folder.join(path).is_dir() {
            let mut inside = BTreeMap::new();
            walk(&self.folder.join(path), "", &mut inside);
            out.extend(inside.keys().map(|n| format!("{path}/{}", n.trim_end_matches('/'))).map(|p| (PathBuf::from(&p), self.before(&p))));
        }
        out
    }
    pub fn files(&self, dir: &str) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        walk(&self.base.join(dir), "", &mut out);
        out
    }
    /// どこかに残っている中身の全部
    pub fn contents(&self) -> BTreeSet<String> {
        ["folder", "bin", "outside"].iter().flat_map(|d| self.files(d).into_values()).collect()
    }
    fn fresh(&self) -> u32 {
        self.made.set(self.made.get() + 1);
        self.made.get()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Meddle {
    /// その場で書き直す
    Edit,
    /// 別名で書いて置き換える
    AtomicSave,
    Delete,
    /// 外を指すリンクに替える
    Link,
    /// フォルダに替える
    Dir,
    /// 入っているフォルダをよそへ移して、外を指すリンクを置く
    ParentLink,
}
pub const MEDDLES: [Meddle; 6] = [Meddle::Edit, Meddle::AtomicSave, Meddle::Delete, Meddle::Link, Meddle::Dir, Meddle::ParentLink];

fn remove(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        fs::remove_dir_all(path).unwrap();
    } else {
        let _ = fs::remove_file(path);
    }
}

/// 本人の操作。入っているフォルダがないなど、できないときは何もしない
pub fn meddle(world: &World, kind: Meddle, target: &str) {
    let path = world.folder.join(target);
    let parent = path.parent().unwrap().to_path_buf();
    if !fs::symlink_metadata(&parent).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let n = world.fresh();
    let token = format!("user-{n}");
    let meta = fs::symlink_metadata(&path).ok();
    match kind {
        Meddle::Edit if meta.as_ref().is_some_and(|m| m.is_file()) => fs::write(&path, token).unwrap(),
        Meddle::Edit if meta.is_some() => {}
        Meddle::Edit => fs::write(&path, token).unwrap(),
        Meddle::AtomicSave => {
            let temp = parent.join(format!("temp-{n}"));
            fs::write(&temp, token).unwrap();
            if meta.is_some_and(|m| m.is_dir()) {
                remove(&path);
            }
            fs::rename(temp, &path).unwrap();
        }
        Meddle::Delete => remove(&path),
        Meddle::Link => {
            remove(&path);
            symlink(world.base.join("outside/secret"), &path).unwrap();
        }
        Meddle::Dir => {
            remove(&path);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("inner"), token).unwrap();
        }
        Meddle::ParentLink if parent != world.folder => {
            fs::rename(&parent, world.base.join(format!("outside/moved-{n}"))).unwrap();
            symlink(world.base.join("outside/decoy"), &parent).unwrap();
        }
        Meddle::ParentLink => {}
    }
}

/// どの手で、何をするか
#[derive(Default)]
pub struct Control {
    /// これまでの手の名前
    pub steps: Vec<&'static str>,
    pub dead: bool,
    /// この番号の手の前（false）か、あと（true）で落ちる
    pub crash: Option<(usize, bool)>,
    /// この番号の手の直前に、本人が割り込む。`@old` は、替えるための書きかけを `old/` に置く所
    pub meddle: Vec<(usize, Meddle, String)>,
    /// 割り込んだ直後ごとの、中身と、フォルダの外
    pub meddled: Vec<Meddled>,
    /// 手の中の割り込み。次の置く、フォルダを作るで、ディスクがしたあと、姿を取り直す前に1回だけする
    pub inside: Option<Inside>,
}

pub type Inside = Box<dyn FnOnce(&World)>;

pub struct Meddled {
    pub before: BTreeSet<String>,
    pub after: BTreeSet<String>,
    pub outside: BTreeMap<String, String>,
}

pub struct Faulty<'a> {
    pub world: &'a World,
    pub disk: LocalDisk,
    pub control: &'a RefCell<Control>,
}

fn crashed() -> io::Error {
    io::Error::other("落ちた")
}

pub fn step<T>(world: &World, control: &RefCell<Control>, name: &'static str, act: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let (n, crash) = {
        let mut c = control.borrow_mut();
        if c.dead {
            return Err(crashed());
        }
        let n = c.steps.len();
        c.steps.push(name);
        for (_, kind, target) in c.meddle.clone().into_iter().filter(|m| m.0 == n) {
            let target = match &*world.spare.borrow() {
                Some(name) if target == "@old" => format!(".eisdrive/old/{name}"),
                _ => target,
            };
            let before = world.contents();
            meddle(world, kind, &target);
            c.meddled.push(Meddled { before, after: world.contents(), outside: world.files("outside") });
        }
        (n, c.crash)
    };
    if crash == Some((n, false)) {
        control.borrow_mut().dead = true;
        return Err(crashed());
    }
    let done = act();
    if crash == Some((n, true)) {
        control.borrow_mut().dead = true;
        return Err(crashed());
    }
    done
}

macro_rules! wrap {
    ($($name:ident($($arg:ident: $type:ty),*) -> $out:ty;)*) => {$(
        fn $name(&self, $($arg: $type),*) -> io::Result<$out> {
            step(self.world, self.control, stringify!($name), || self.disk.$name($($arg),*))
        }
    )*};
}

impl Faulty<'_> {
    /// [`Control::inside`] があれば、して、道の名前で姿を取り直す（本物のディスクの口と同じ順）
    fn after(&self, path: &Path, stat: Stat) -> io::Result<Stat> {
        let Some(inside) = self.control.borrow_mut().inside.take() else { return Ok(stat) };
        inside(self.world);
        Ok(self.disk.stat(path)?.ok_or(io::ErrorKind::NotFound)?.1)
    }
}

impl Disk for Faulty<'_> {
    wrap! {
        root() -> Root;
        scan() -> Scan;
        stat(path: &Path) -> Option<(Sort, Stat)>;
        list(dir: &Path) -> Option<Vec<OsString>>;
        hash(path: &Path) -> Option<(Hash, Stat)>;
        read(path: &Path) -> Box<dyn Read>;
        keep_mode(new: &Path, like: &Path, exec: bool) -> ();
        prepare() -> ();
        put_mark(new: &Path) -> ();
        set_exec(path: &Path, ino: u64, hash: Hash, exec: bool) -> Option<Stat>;
        exchange(a: &Path, b: &Path) -> ();
        discard(part: Part, name: &str) -> ();
        sync(dir: &Path) -> ();
        full(path: &Path) -> PathBuf;
        swap(new: &Path, to: &Path) -> Stat;
        rename(from: &Path, to: &Path) -> Stat;
        clone_file(from: &Path, to: &Path) -> Option<Stat>;
        set_aside(path: &Path, old: &Path) -> ();
        remove_empty_dir(path: &Path) -> ();
    }
    fn place(&self, new: &Path, to: &Path) -> io::Result<Stat> {
        step(self.world, self.control, "place", || self.after(to, self.disk.place(new, to)?))
    }
    fn make_dir(&self, path: &Path) -> io::Result<Stat> {
        step(self.world, self.control, "make_dir", || self.after(path, self.disk.make_dir(path)?))
    }
    fn create(&self, new: &Path, from: &mut dyn Read, mtime: i64, exec: bool) -> io::Result<(Hash, Stat)> {
        step(self.world, self.control, "create", || self.disk.create(new, from, mtime, exec))
    }
}

/// 落ちても残る記録
#[derive(Default)]
pub struct Book {
    pub records: BTreeMap<u64, Record>,
    last: u64,
}

pub struct Mem<'a> {
    pub world: &'a World,
    pub book: &'a RefCell<Book>,
    pub control: &'a RefCell<Control>,
}

impl Journal for Mem<'_> {
    fn put(&mut self, record: &Record) -> io::Result<u64> {
        step(self.world, self.control, "journal.put", || {
            let mut book = self.book.borrow_mut();
            book.last += 1;
            let no = book.last;
            match &record.step {
                Step::Replace { file: Staged { name, .. }, .. } | Step::SetAside { name, .. } => {
                    *self.world.spare.borrow_mut() = Some(name.clone());
                }
                _ => {}
            }
            book.records.insert(no, record.clone());
            Ok(no)
        })
    }
    fn done(&mut self, no: u64) -> io::Result<()> {
        step(self.world, self.control, "journal.done", || {
            self.book.borrow_mut().records.remove(&no);
            Ok(())
        })
    }
    fn open(&self) -> io::Result<Vec<(u64, Record)>> {
        step(self.world, self.control, "journal.open", || Ok(self.book.borrow().records.clone().into_iter().collect()))
    }
}

pub struct TestBin<'a> {
    pub world: &'a World,
    pub control: &'a RefCell<Control>,
}

impl Bin for TestBin<'_> {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        step(self.world, self.control, "bin.put", || {
            let name = path.file_name().unwrap().to_string_lossy();
            let to = self.world.base.join(format!("bin/{}-{name}", self.world.fresh()));
            fs::rename(path, &to)?;
            Ok(to)
        })
    }
}

pub type Faulted<'a, 'w> = Writer<'a, Faulty<'w>, Mem<'w>, TestBin<'w>>;

/// 呼ぶ側に伝わったもの
#[derive(Default)]
pub struct Told {
    pub done: Vec<Did>,
    /// しなかったが、`old/` に残ったと伝わったもの
    pub kept: Vec<Old>,
}

impl Told {
    /// `old/` の中のこの名前が、伝わっている
    pub fn knows(&self, name: &str) -> bool {
        self.done.iter().filter_map(|d| d.old.as_ref()).chain(&self.kept).any(|o| o.name == name)
    }
    /// 本人の直しとして扱うように伝わっている
    pub fn keeps(&self, name: &str) -> bool {
        self.done.iter().any(|d| d.changed && d.old.as_ref().is_some_and(|o| o.name == name)) || self.kept.iter().any(|o| o.name == name)
    }
}

/// 呼ぶ側のまね：伝わったものは控えに入れて（ここでは `told` に足して）、記録を消す
pub fn take(writer: &mut Faulted, told: &mut Told, outcome: Outcome) -> io::Result<Option<Did>> {
    match outcome {
        Outcome::Done(did) => {
            told.done.push(did.clone());
            writer.finish(did.no)?;
            Ok(Some(did))
        }
        Outcome::Differs(Some(kept)) => {
            told.kept.push(kept.old);
            writer.finish(kept.no)?;
            Ok(None)
        }
        Outcome::Differs(None) => Ok(None),
    }
}

/// まとめた名前の変更を、終わりまで進める。呼ぶ側と同じく、1手ごとに控えに入れる
pub fn run_moves(writer: &mut Faulted, told: &mut Told, moves: &mut Moves) -> io::Result<()> {
    while let Some(turn) = writer.next_move(moves)? {
        take(writer, told, turn.outcome)?;
    }
    Ok(())
}

impl World {
    /// `from` を `to` へ。姿は、いまのもの
    pub fn moves(&self, list: &[(&str, &str)]) -> Moves {
        let one = |(from, to): &(&str, &str)| Shift { note: "n".into(), from: from.into(), to: to.into(), before: self.before(from) };
        Moves::new(list.iter().map(one).collect())
    }
}

pub fn recover(writer: &mut Faulted, told: &mut Told) -> io::Result<()> {
    let recovered = writer.recover()?;
    if let Some((_, record, error)) = recovered.failed.into_iter().next() {
        return Err(io::Error::other(format!("{record:?}: {error}")));
    }
    if let Some(error) = recovered.cleanup {
        return Err(error);
    }
    for (no, _, next) in recovered.next {
        match next {
            Next::Done(did) => told.done.push(did),
            Next::Restored(old) | Next::Redecide(old) => told.kept.extend(old),
        }
        writer.finish(no)?;
    }
    Ok(())
}

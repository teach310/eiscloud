//! 本物の見直しとつないで、断られた書き込みを捨てても、本人の中身が残ることを確かめる

mod common;

use std::cell::{Cell, RefCell};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::{Site, Switches, wait};
use eisdrive::Hash;
use eisdrive::gate::{Answer, Limits, Question};
use eisdrive::name::Os;
use eisdrive::plan::Settings;
use eisdrive::ports::{Ask, Bin};
use eisdrive::state::{Blob, Server};
use eisdrive::tree::Place;
use eisdrive_disk::local::LocalDisk;
use eisdrive_link::{Area, Fetched, Link, Remote};
use eisdrive_store::Store;
use eisdrive_sync::Engine;

struct Trash(PathBuf, Cell<u32>);
impl Bin for Trash {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        self.1.set(self.1.get() + 1);
        let at = self.0.join(self.1.get().to_string());
        fs::rename(path, &at)?;
        Ok(at)
    }
}
struct Nobody;
impl Ask for Nobody {
    fn show(&self, _: &[&Question]) {}
    fn answers(&self) -> Vec<(u64, Answer)> {
        Vec::new()
    }
}

/// 見直しに渡したあとも、試験から同じ [`Link`] を見られるようにする
struct Shared(Rc<RefCell<Link>>);
impl Remote for Shared {
    fn state(&mut self, area: Area) -> io::Result<Option<Server>> {
        self.0.borrow_mut().state(area)
    }
    fn version(&mut self, area: Area, id: &str) -> io::Result<Option<String>> {
        self.0.borrow_mut().version(area, id)
    }
    fn spool(&mut self, area: Area) -> io::Result<PathBuf> {
        self.0.borrow_mut().spool(area)
    }
    fn upload(&mut self, area: Area, copy: &Path, hash: Hash, size: u64) -> io::Result<String> {
        self.0.borrow_mut().upload(area, copy, hash, size)
    }
    fn put(&mut self, area: Area, id: &str, data: &str, file: Option<&Blob>, ver: Option<&str>) -> io::Result<bool> {
        self.0.borrow_mut().put(area, id, data, file, ver)
    }
    fn delete(&mut self, area: Area, id: &str, ver: &str, mark: &str) -> io::Result<bool> {
        self.0.borrow_mut().delete(area, id, ver, mark)
    }
    fn fetch(&mut self, area: Area, id: &str, blob: &Blob) -> io::Result<Fetched> {
        self.0.borrow_mut().fetch(area, id, blob)
    }
    fn release(&mut self, area: Area, path: &Path) -> io::Result<()> {
        self.0.borrow_mut().release(area, path)
    }
}

struct Pc {
    link: Rc<RefCell<Link>>,
    engine: Engine<LocalDisk, Trash, Shared, Nobody>,
    folder: PathBuf,
    switches: Arc<Switches>,
    now: i64,
}

impl Pc {
    fn new(site: &Site) -> Pc {
        let (data, group) = site.register();
        let switches = Arc::new(Switches::default());
        let link = Rc::new(RefCell::new(site.link(&data, &group, &switches)));
        let base = data.with_extension("drive");
        for dir in ["folder", "bin"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        let store = Store::open(&base.join("state")).unwrap();
        let random = Box::new(|| {
            let mut bytes = [0; 16];
            eiscloud_client::outside::entropy(&mut bytes);
            bytes
        });
        let mut engine = Engine::new(store, Trash(base.join("bin"), Cell::new(0)), Shared(link.clone()), Nobody, random);
        let folder = base.join("folder").canonicalize().unwrap();
        let mut disk = LocalDisk::open(&folder).unwrap();
        disk.quiet = 0;
        let place = Place { os: Os::Linux, root: folder.as_os_str().len(), path: 4000 };
        let settings = Settings { place, limits: Limits::default(), offset: 0, most: None, large: 20 << 20, large_wait: 600_000 };
        engine.add(Area::Mine, disk, settings);
        let mut pc = Pc { link, engine, folder, switches, now: eiscloud_client::outside::clock() };
        wait(|| {
            pc.look();
            pc.engine.adopt(Area::Mine).is_ok()
        });
        pc
    }

    fn look(&mut self) {
        self.now += 40_000;
        self.engine.look(self.now);
    }

    /// 断られて、まだ捨てていない件の数
    fn held(&self) -> usize {
        self.link.borrow().held().unwrap().len()
    }

    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.folder.join(name)).ok()
    }
}

fn until(pcs: &mut [&mut Pc], mut done: impl FnMut(&[&mut Pc]) -> bool) {
    wait(|| {
        for pc in pcs.iter_mut() {
            pc.look();
        }
        done(pcs)
    });
}

#[test]
fn 断られた新しいファイルと直しは_捨てたあとで_もう一度送る() {
    let site = Site::new();
    let mut a = Pc::new(&site);
    let mut b = Pc::new(&site);

    fs::write(a.folder.join("edit.txt"), "old").unwrap();
    until(&mut [&mut a, &mut b], |p| p[1].read("edit.txt").as_deref() == Some("old"));

    a.switches.poison.store(true, Ordering::SeqCst);
    fs::write(a.folder.join("edit.txt"), "newer").unwrap();
    fs::write(a.folder.join("add.txt"), "added").unwrap();
    until(&mut [&mut a], |p| p[0].held() == 2);
    a.switches.poison.store(false, Ordering::SeqCst);
    b.look();
    assert_eq!(b.read("edit.txt").as_deref(), Some("old"));
    assert_eq!(b.read("add.txt"), None);
    assert_eq!(a.read("edit.txt").as_deref(), Some("newer"));
    assert_eq!(a.read("add.txt").as_deref(), Some("added"));

    let later = a.switches.clone();
    until(&mut [&mut a, &mut b], |p| {
        later.later.fetch_add(61_000, Ordering::SeqCst);
        p[1].read("edit.txt").as_deref() == Some("newer") && p[1].read("add.txt").as_deref() == Some("added")
    });
    assert_eq!(a.read("edit.txt").as_deref(), Some("newer"));
    assert_eq!(a.read("add.txt").as_deref(), Some("added"));
}

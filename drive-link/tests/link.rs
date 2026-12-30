//! docs/eisdrive.md の「本物の通信」の決まりを、1つずつ

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{Device, Site, Temp, ready, wait};
use eisdrive::Hash;
use eisdrive::node::{Kind, Node};
use eisdrive::state::{Blob, Server, There};
use eisdrive_link::{Area, Code, Fetched, Link, Remote};

const MINE: Area = Area::Mine;

fn data(kind: Kind, name: &str) -> String {
    eisdrive::node::write(&Node {
        kind,
        name: name.into(),
        parent: None,
        place: 1,
        content: i64::from(kind == Kind::File),
        past: Vec::new(),
        made: 1,
        mtime: 1,
        exec: false,
    })
}

/// 見直しがするように、写しを置いて預ける
fn upload(link: &mut Link, bytes: &[u8]) -> (String, Hash, u64) {
    let copy = link.spool(MINE).unwrap();
    fs::write(&copy, bytes).unwrap();
    let (size, text) = eiscloud_client::file_hash(bytes).unwrap();
    let mut hash = Hash::default();
    for (i, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap();
    }
    (link.upload(MINE, &copy, hash, size).unwrap(), hash, size)
}

fn put_file(d: &mut Device, id: &str, name: &str, bytes: &[u8]) -> Blob {
    let (file, hash, size) = upload(&mut d.link, bytes);
    let blob = Blob { file, hash, size };
    assert!(d.link.put(MINE, id, &data(Kind::File, name), Some(&blob), None).unwrap());
    blob
}

fn server(d: &mut Device) -> Server {
    d.link.state(MINE).unwrap().expect("そろっている")
}

fn delivered(d: &mut Device) {
    wait(|| d.link.pending().unwrap() == 0);
}

fn name_of(server: &Server, id: &str) -> Option<String> {
    server.get(id)?.as_live().map(|live| live.node.name.clone())
}

fn contents(bytes: usize) -> Vec<u8> {
    (0..bytes).map(|i| (i / 7 % 251) as u8).collect()
}

fn get(d: &mut Device, blob: &Blob) -> PathBuf {
    let mut path = None;
    wait(|| match d.link.fetch(MINE, "x", blob).unwrap() {
        Fetched::Ready(to) => {
            path = Some(to);
            true
        }
        Fetched::Busy => false,
        Fetched::Failed => panic!("受け取れない"),
    });
    path.unwrap()
}

#[test]
fn 一度も同期が終わらないうちは_何も答えない() {
    let site = Site::new();
    let (data_dir, group) = site.register();
    let switches = std::sync::Arc::new(common::Switches::default());
    switches.offline.store(true, Ordering::SeqCst);
    let mut link = site.link(&data_dir, &group, &switches);
    assert_eq!(link.state(MINE).unwrap(), None);
    assert_eq!(link.version(MINE, "a").unwrap(), None);
    assert!(!link.put(MINE, "a", &data(Kind::Dir, "a"), None, None).unwrap());
    switches.offline.store(false, Ordering::SeqCst);
    link.wake().unwrap();
    ready(&mut link);
    assert_eq!(link.state(MINE).unwrap(), Some(Server::new()));
    assert!(link.changes().recv_timeout(Duration::from_secs(5)).is_ok());
}

#[test]
fn 同期の続きが残っている間は_何も答えない() {
    let site = Site::new();
    let mut a = site.device();
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    b.switches.more.store(true, Ordering::SeqCst);
    assert!(a.link.put(MINE, "d1", &data(Kind::Dir, "one"), None, None).unwrap());
    delivered(&mut a);
    wait(|| b.link.state(MINE).unwrap().is_none());
    assert_eq!(b.link.version(MINE, "d1").unwrap(), None);
    b.switches.more.store(false, Ordering::SeqCst);
    wait(|| b.link.state(MINE).unwrap().is_some_and(|s| s.contains_key("d1")));
}

#[test]
fn 書くと直すと消すは_版が合うときだけ() {
    let site = Site::new();
    let mut a = site.device();
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    assert!(a.link.put(MINE, "d1", &data(Kind::Dir, "one"), None, None).unwrap());
    let first = a.link.version(MINE, "d1").unwrap().unwrap();
    assert!(!a.link.put(MINE, "d1", &data(Kind::Dir, "two"), None, None).unwrap());
    assert!(a.link.put(MINE, "d1", &data(Kind::Dir, "two"), None, Some(&first)).unwrap());
    assert!(!a.link.delete(MINE, "d1", &first, "mark-a").unwrap());
    delivered(&mut a);
    wait(|| name_of(&server(&mut b), "d1").as_deref() == Some("two"));
    let ver = b.link.version(MINE, "d1").unwrap().unwrap();
    assert!(b.link.delete(MINE, "d1", &ver, "mark-b").unwrap());
    assert!(matches!(server(&mut b).get("d1"), Some(There::Gone(Some(_)))));
    delivered(&mut b);
    wait(|| matches!(server(&mut a).get("d1"), Some(There::Gone(_))));
    assert_eq!(a.link.version(MINE, "d1").unwrap(), None);
}

#[test]
fn 預けたファイルは_ほかの端末が受け取れる() {
    let site = Site::new();
    let mut a = site.device();
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    let bytes = contents(100_000);
    let blob = put_file(&mut a, "f1", "one.bin", &bytes);
    delivered(&mut a);
    wait(|| server(&mut b).contains_key("f1"));
    assert_eq!(server(&mut b)["f1"].as_live().unwrap().blob, Some(blob.clone()));
    let to = get(&mut b, &blob);
    assert_eq!(fs::read(&to).unwrap(), bytes);
    assert_eq!(b.link.fetch(MINE, "f1", &blob).unwrap(), Fetched::Ready(to.clone()));
    b.link.release(MINE, &to).unwrap();
    assert!(!to.exists());
    // 端末の記録に、中身を二重に残さない
    wait(|| stored(&a.data) == 0 && stored(&b.data) == 0);
}

/// 通信の部品が持っている中身の量
fn stored(dir: &std::path::Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => stored(&e.path()),
            // 記録そのものと、そのための空きは数えない
            Ok(m) if !e.file_name().to_string_lossy().starts_with("cloud.") => m.len(),
            _ => 0,
        })
        .sum()
}

#[test]
fn まだ送っていないファイルを使う件は_送ってから1回だけ同期する() {
    let site = Site::new();
    let (data_dir, group) = site.register();
    let switches = Arc::default();
    // 定期の同期が数に混ざらないように、間を長くする
    let mut link = site.link_every(&data_dir, &group, &switches, 600_000);
    ready(&mut link);
    let syncs = || switches.syncs.load(Ordering::SeqCst);
    let before = syncs();
    let (file, hash, size) = upload(&mut link, b"abc");
    let blob = Blob { file, hash, size };
    // 断られたあとの書き直しと、同じファイルを使う2件目
    assert!(!link.put(MINE, "f1", &data(Kind::File, "one"), Some(&blob), Some("no-such-version")).unwrap());
    assert!(link.put(MINE, "f1", &data(Kind::File, "one"), Some(&blob), None).unwrap());
    assert!(link.put(MINE, "f2", &data(Kind::File, "two"), Some(&blob), None).unwrap());
    wait(|| link.pending().unwrap() == 0);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(syncs() - before, 1);
}

#[test]
fn 預けたものが違えば_失敗にする() {
    let site = Site::new();
    let mut a = site.device();
    ready(&mut a.link);
    let copy = a.link.spool(MINE).unwrap();
    fs::write(&copy, b"abc").unwrap();
    assert!(a.link.upload(MINE, &copy, Hash::default(), 3).is_err());
}

#[test]
fn つながらない間に_同じ中身を使い回しても_形が分かる() {
    let site = Site::new();
    let mut a = site.device();
    ready(&mut a.link);
    let blob = put_file(&mut a, "f1", "one", b"same");
    delivered(&mut a);
    a.switches.offline.store(true, Ordering::SeqCst);
    assert!(a.link.put(MINE, "f2", &data(Kind::File, "two"), Some(&blob), None).unwrap());
    assert_eq!(server(&mut a)["f2"].as_live().unwrap().blob, Some(blob));
}

/// ほかの端末が置いた f1 の版だけを受け取って（一覧は読まない）、消えるまで待つ
fn gone_original(a: &mut Device, b: &mut Device) -> Blob {
    let blob = put_file(b, "f1", "one", b"same");
    delivered(b);
    wait(|| a.link.version(MINE, "f1").unwrap().is_some());
    let ver = b.link.version(MINE, "f1").unwrap().unwrap();
    assert!(b.link.delete(MINE, "f1", &ver, "mark").unwrap());
    delivered(b);
    wait(|| matches!(a.link.version(MINE, "f1"), Ok(None)));
    blob
}

#[test]
fn 使い回す元が_一覧を読んだあと書くまでに消えても_形が分かる() {
    let site = Site::new();
    let mut a = site.device();
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    let blob = gone_original(&mut a, &mut b);
    a.switches.offline.store(true, Ordering::SeqCst);
    assert!(a.link.put(MINE, "f2", &data(Kind::File, "two"), Some(&blob), None).unwrap());
    // 一覧を読み直しても、覚えたままにする
    for _ in 0..2 {
        assert_eq!(server(&mut a)["f2"].as_live().unwrap().blob, Some(blob.clone()));
    }
}

#[test]
fn ほかのまとまりの一覧を読んでも_使い回した件の形が分かる() {
    let site = Site::new();
    let (data_dir, group) = site.register();
    let family = site.family(&data_dir);
    let switches = Arc::new(common::Switches::default());
    let groups = vec![(MINE, group.clone()), (Area::Family, family)];
    let link = site.link_groups(&data_dir, groups, &switches, 100);
    let mut a = Device { link, data: data_dir, group, switches };
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    let blob = gone_original(&mut a, &mut b);
    a.switches.offline.store(true, Ordering::SeqCst);
    assert!(a.link.put(MINE, "f2", &data(Kind::File, "two"), Some(&blob), None).unwrap());
    wait(|| a.link.state(Area::Family).unwrap().is_some());
    assert_eq!(server(&mut a)["f2"].as_live().unwrap().blob, Some(blob));
}

/// 開き直したあとは、ここから引く
#[test]
fn ほかの端末のファイルも_件の版があれば_記録からハッシュと大きさが引ける() {
    let site = Site::new();
    let mut a = site.device();
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    let blob = put_file(&mut b, "f1", "one", b"same");
    delivered(&mut b);
    wait(|| a.link.version(MINE, "f1").unwrap().is_some());
    let Device { link, data: data_dir, group, .. } = a;
    drop(link);
    let hex: String = blob.hash.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(site.file_info(&data_dir, &group, &blob.file), Some((blob.size as i64, hex)));
    assert_eq!(site.file_info(&data_dir, &group, "no-such-file"), None);
}

#[test]
fn 断られた書き込みは_分からないものにして_間を空けて捨てる() {
    let site = Site::new();
    let mut a = site.device();
    ready(&mut a.link);
    assert!(a.link.put(MINE, "d1", &data(Kind::Dir, "old"), None, None).unwrap());
    delivered(&mut a);
    let ver = a.link.version(MINE, "d1").unwrap().unwrap();
    a.switches.poison.store(true, Ordering::SeqCst);
    assert!(a.link.put(MINE, "d1", &data(Kind::Dir, "new"), None, Some(&ver)).unwrap());
    wait(|| !a.link.held().unwrap().is_empty());
    let held = a.link.held().unwrap();
    assert_eq!((held[0].id.as_str(), held[0].reason, held[0].kept), ("d1", Code::Invalid, false));
    assert_eq!(server(&mut a).get("d1"), Some(&There::Strange));
    assert_eq!(a.link.version(MINE, "d1").unwrap(), None);
    assert!(!a.link.put(MINE, "d1", &data(Kind::Dir, "again"), None, Some(&ver)).unwrap());
    // 1分たつまでは、捨てない
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(a.link.held().unwrap().len(), 1);
    a.switches.poison.store(false, Ordering::SeqCst);
    a.switches.later.fetch_add(61_000, Ordering::SeqCst);
    wait(|| a.link.held().unwrap().is_empty());
    assert_eq!(name_of(&server(&mut a), "d1").as_deref(), Some("old"));
    let ver = a.link.version(MINE, "d1").unwrap().unwrap();
    assert!(a.link.put(MINE, "d1", &data(Kind::Dir, "new"), None, Some(&ver)).unwrap());
    delivered(&mut a);
    assert!(a.link.held().unwrap().is_empty());
}

#[test]
fn 断られた答えの件は_すぐ捨てる() {
    let site = Site::new();
    let mut a = site.device();
    ready(&mut a.link);
    a.switches.poison.store(true, Ordering::SeqCst);
    assert!(a.link.put(MINE, "c1", r#"{"v":1,"k":"a","at":1,"ok":[]}"#, None, None).unwrap());
    wait(|| a.link.pending().unwrap() == 0 && a.link.held().unwrap().is_empty());
    assert!(!server(&mut a).contains_key("c1"));
}

#[test]
fn 受け取りが切れたら_一度だけ失敗と答えて_続きから受け取る() {
    let site = Site::new();
    let mut a = site.device();
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    let bytes = contents(9 << 20);
    let blob = put_file(&mut a, "f1", "big", &bytes);
    delivered(&mut a);
    wait(|| server(&mut b).contains_key("f1"));
    b.switches.cut_after.store(5 << 20, Ordering::SeqCst);
    wait(|| b.link.fetch(MINE, "f1", &blob).unwrap() == Fetched::Failed);
    b.switches.cut_after.store(0, Ordering::SeqCst);
    b.switches.received.lock().unwrap().clear();
    let to = get(&mut b, &blob);
    assert!(b.switches.received.lock().unwrap()[0] > 0);
    assert!(fs::read(to).unwrap() == bytes);
}

#[test]
fn 受け取りの途中で終わっても_開き直せば続きから() {
    let site = Site::new();
    let mut a = site.device();
    let Device { link: mut b, data: dir, group, switches } = site.device();
    ready(&mut a.link);
    ready(&mut b);
    let bytes = contents(9 << 20);
    let blob = put_file(&mut a, "f1", "big", &bytes);
    delivered(&mut a);
    wait(|| b.state(MINE).unwrap().unwrap().contains_key("f1"));
    switches.hang_after.store(5 << 20, Ordering::SeqCst);
    assert_eq!(b.fetch(MINE, "f1", &blob).unwrap(), Fetched::Busy);
    wait(|| fs::read_dir(dir.join("fetch")).unwrap().flatten().any(|e| e.metadata().is_ok_and(|m| m.len() >= 4 << 20)));
    drop(b);
    switches.hang_after.store(0, Ordering::SeqCst);
    switches.received.lock().unwrap().clear();
    let mut b = Device { link: site.link(&dir, &group, &switches), data: dir, group, switches };
    ready(&mut b.link);
    let to = get(&mut b, &blob);
    assert!(b.switches.received.lock().unwrap()[0] > 0);
    assert!(fs::read(to).unwrap() == bytes);
}

#[test]
fn 残っていた受け取り先は_合っていれば使い_違えば取り直す() {
    let site = Site::new();
    let mut a = site.device();
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    let blob = put_file(&mut a, "f1", "one", b"right");
    delivered(&mut a);
    wait(|| server(&mut b).contains_key("f1"));
    let to = b.data.join("fetch").join(&blob.file);
    fs::write(&to, b"right").unwrap();
    assert_eq!(get(&mut b, &blob), std::path::absolute(&to).unwrap());
    assert!(b.switches.received.lock().unwrap().is_empty());
    b.link.release(MINE, &std::path::absolute(&to).unwrap()).unwrap();
    fs::write(&to, b"wrong").unwrap();
    assert_eq!(fs::read(get(&mut b, &blob)).unwrap(), b"right");
}

#[test]
fn 壊れた中身は渡さない() {
    let site = Site::new();
    let mut a = site.device();
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    let blob = put_file(&mut a, "f1", "one", &contents(1000));
    delivered(&mut a);
    wait(|| server(&mut b).contains_key("f1"));
    b.switches.corrupt.store(true, Ordering::SeqCst);
    wait(|| b.link.fetch(MINE, "f1", &blob).unwrap() == Fetched::Failed);
    assert!(!b.data.join("fetch").join(&blob.file).exists());
    b.switches.corrupt.store(false, Ordering::SeqCst);
    assert_eq!(fs::read(get(&mut b, &blob)).unwrap(), contents(1000));
}

#[test]
fn 受け取りは同時に2つまで() {
    let site = Site::new();
    let mut a = site.device();
    let mut b = site.device();
    ready(&mut a.link);
    ready(&mut b.link);
    let blobs: Vec<Blob> = (0..3).map(|i| put_file(&mut a, &format!("f{i}"), &format!("n{i}"), &[i; 100])).collect();
    delivered(&mut a);
    wait(|| server(&mut b).len() == 3);
    b.switches.hang_after.store(1, Ordering::SeqCst);
    for blob in &blobs {
        assert_eq!(b.link.fetch(MINE, "x", blob).unwrap(), Fetched::Busy);
    }
    wait(|| b.switches.received.lock().unwrap().len() == 2);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(b.link.fetch(MINE, "x", &blobs[2]).unwrap(), Fetched::Busy);
    assert_eq!(b.switches.received.lock().unwrap().len(), 2);
}

#[test]
fn 一時フォルダの外は消さない() {
    let temp = Temp::new();
    let site = Site::new();
    let mut a = site.device();
    ready(&mut a.link);
    let other = temp.path().join("0123456789abcdef");
    fs::write(&other, b"keep").unwrap();
    a.link.release(MINE, &other).unwrap();
    assert!(other.exists());
}

#[test]
fn 通信用のスレッドが止まったら_どの口も失敗する() {
    let site = Site::new();
    let mut a = site.device();
    ready(&mut a.link);
    a.switches.panic.store(true, Ordering::SeqCst);
    a.link.wake().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(a.link.state(MINE).is_err());
    assert!(a.link.put(MINE, "d", &data(Kind::Dir, "d"), None, None).is_err());
    assert!(a.link.spool(MINE).is_err());
    assert!(a.link.held().is_err());
}

#[test]
fn 通信用のスレッドが止まったら_呼ばなくても合図が鳴る() {
    let site = Site::new();
    let mut a = site.device();
    ready(&mut a.link);
    // 写しを持っている人がいても、切れるのを待たない
    let _waker = a.link.waker();
    while a.link.changes().recv_timeout(Duration::from_millis(500)).is_ok() {}
    a.switches.panic.store(true, Ordering::SeqCst);
    a.link.wake().unwrap();
    // 次の同期で止まる。起きたときには、口がエラーになっている
    a.link.changes().recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(a.link.outcome().is_err());
}

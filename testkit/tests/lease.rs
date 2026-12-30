//! 送る役の期限を書き直す間隔。時刻は試験が決め、サーバーの代わりに「もうある」と返す

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use eiscloud_client::outside::{Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted};
use eiscloud_client::protocol::Scope;
use eiscloud_client::store::Store;
use eiscloud_client::{Body, Cloud, Options};

const START: i64 = 1_900_000_000_000;
const LEASE: i64 = 15_000;

#[derive(Clone)]
struct Still {
    now: Rc<Cell<i64>>,
    made: Rc<Cell<u8>>,
    dir: PathBuf,
    /// 送り始めるたびに見た、記録の期限
    seen: Rc<RefCell<Vec<i64>>>,
}
impl Outside for Still {
    fn now(&self) -> i64 {
        self.now.get()
    }
    fn random(&self, out: &mut [u8]) {
        self.made.set(self.made.get() + 1);
        out.fill(self.made.get());
    }
    fn sleep(&self, _: u64) -> Later<'_, ()> {
        Box::pin(std::future::pending())
    }
    fn offload(&self, work: Box<dyn FnOnce() + Send>) -> Later<'_, ()> {
        work();
        Box::pin(async {})
    }
}
/// 登録と、送り始め（「もうある」と返す）だけができる
impl Net for Still {
    fn call<'a>(&'a self, path: &'a str, _: Option<&'a str>, _: String) -> Later<'a, Result<Reply, Offline>> {
        let [p, d, k, s, v] = ["a", "b", "c", "d", "e"].map(|c| c.repeat(32));
        let body = format!(r#"{{"person":"{p}","device":"{d}","key":"{k}","secret":"{s}","server":"{v}"}}"#);
        let reply = match path {
            "/v1/register" => Ok(Reply { status: 200, body, server: None }),
            "/v1/files/begin" => {
                let n = self.seen.borrow().len();
                self.seen.borrow_mut().push(until(&self.dir));
                // 次のファイルの時刻。はじめに書いてから、ちょうど1秒と、それを過ぎたところ
                self.now.set(START + [1000, 1001, 1001][n]);
                Ok(Reply { status: 200, body: r#"{"done":true}"#.into(), server: None })
            }
            _ => Err(Offline),
        };
        Box::pin(async move { reply })
    }
    fn send<'a>(&'a self, _: &'a str, _: PartInfo<'a>, _: Body, _: &'a dyn Fn(u64)) -> Later<'a, Result<Reply, Offline>> {
        Box::pin(async { Err(Offline) })
    }
    fn receive<'a>(&'a self, _: &'a str, _: Wanted<'a>, _: u64) -> Later<'a, Result<Received, Offline>> {
        Box::pin(async { Err(Offline) })
    }
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn until(dir: &std::path::Path) -> i64 {
    let sql = "SELECT v FROM meta WHERE k = 'sending'";
    let v: String = Store::open(dir).expect("開く").raw.query_row(sql, [], |r| r.get(0)).expect("送る役");
    let (_, rest) = v.split_once(r#""until":"#).expect("期限");
    rest.trim_end_matches('}').parse().expect("数")
}

#[test]
fn 送る役の期限は_前に書いてから1秒を過ぎたら書き直す() {
    let dir = Temp(std::env::temp_dir().join(format!("eiscloud-lease-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
    runtime.block_on(async {
        let still = Still { now: Rc::new(Cell::new(START)), made: Rc::default(), dir: dir.0.clone(), seen: Rc::default() };
        let store = Rc::new(Store::open(&dir.0).expect("開く"));
        let cloud = Cloud::open(store, Rc::new(still.clone()), Rc::new(still.clone()), Options::default()).await.expect("開く");
        cloud.register("code", "device").await.expect("登録");
        let group = cloud.write(|w| w.create_group("g", Scope::Private)).await.expect("まとまり");
        for name in ["one", "two", "three"] {
            let file = cloud.add_file(&group, &b"abc"[..]).await.expect("足す");
            cloud.write(|w| drop(w.put_if(&group, name, "{}", &[file], None))).await.expect("書く");
        }
        cloud.send_queued().await;
        assert_eq!(*still.seen.borrow(), [START + LEASE, START + LEASE, START + 1001 + LEASE]);
    });
}

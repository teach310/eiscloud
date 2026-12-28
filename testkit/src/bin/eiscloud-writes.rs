//! 端末の同期の部品に、2件ずつまとめて書かせ続ける。書けたと返るたびに、その番号を出す。
//! test/rust.test.ts が、途中で強制終了する。書く速さを測るのにも使う

#![forbid(unsafe_code)]

use std::io::Write as _;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use eiscloud_client::outside::{Later, Net, Offline, Real, Reply};
use eiscloud_client::protocol::Scope;
use eiscloud_client::store::Store;
use eiscloud_client::{Cloud, Options};

/// 登録だけを受け付ける
struct Fake;
impl Net for Fake {
    fn call<'a>(&'a self, path: &'a str, _key: Option<&'a str>, _body: String) -> Later<'a, Result<Reply, Offline>> {
        let id = |c: &str| c.repeat(32);
        let body = format!(
            r#"{{"person":"{}","device":"{}","key":"{}","secret":"{}","server":"{}"}}"#,
            id("a"),
            id("b"),
            id("c"),
            id("d"),
            id("e")
        );
        let reply = if path == "/v1/register" { Ok(Reply { status: 200, body, server: None }) } else { Err(Offline) };
        Box::pin(async move { reply })
    }
}
/// 待つところのない仕事を、終わりまで動かす
fn now<T>(work: impl Future<Output = T>) -> T {
    match pin!(work).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("待つところはないはず"),
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("フォルダ");
    let count: u64 = args.next().and_then(|n| n.parse().ok()).expect("回数");
    let store = Rc::new(Store::open(Path::new(&dir)).expect("開く"));
    let cloud = Cloud::open(store, Rc::new(Fake), Rc::new(Real), Options { merge_ms: 0 }).expect("開く");
    if cloud.person().is_none() {
        now(cloud.register("x", "x")).expect("登録");
    }
    let from = cloud.pending_count().expect("数") as u64;
    let group = match cloud.groups("notes").expect("まとまり").first() {
        Some(g) => g.group.clone(),
        None => now(cloud.write(|w| w.create_group("notes", Scope::Private))).expect("作る"),
    };
    let mut out = std::io::stdout().lock();
    for n in from..from + count {
        now(cloud.write(|w| {
            w.put(&group, &format!("a{n}"), &n.to_string(), &[]);
            w.put(&group, &format!("b{n}"), &n.to_string(), &[]);
        }))
        .expect("書く");
        writeln!(out, "{n}").and_then(|()| out.flush()).expect("出す");
    }
}

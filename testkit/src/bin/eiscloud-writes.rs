//! 端末の同期の部品に、2件ずつまとめて書かせ続ける。書けたと返るたびに、その番号を出す。
//! 3つ目に大きさを渡すと、代わりに、その大きさのファイルを足し続け、足せたと返るたびに、その ID と、中身の1文字を出す。
//! 回数の代わりに forget を渡すと、全部消す。held を渡すと、送れなかった分を読み、100 個目を持ったまま、標準入力が閉じるのを待つ。
//! test/rust.test.ts が、途中で強制終了したり、書ける大きさを絞ったり、使うメモリを見たりする。書く速さを測るのにも使う

#![forbid(unsafe_code)]

use std::io::{Read as _, Write as _};
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use eiscloud_client::Body;
use eiscloud_client::outside::{Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted, clock, entropy};
use eiscloud_client::protocol::Scope;
use eiscloud_client::store::Store;
use eiscloud_client::{Cloud, Held, Options};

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
    fn send<'a>(&'a self, _: &'a str, _: PartInfo<'a>, _: Body, _: &'a dyn Fn(u64)) -> Later<'a, Result<Reply, Offline>> {
        Box::pin(async { Err(Offline) })
    }
    fn receive<'a>(&'a self, _: &'a str, _: Wanted<'a>, _: u64) -> Later<'a, Result<Received, Offline>> {
        Box::pin(async { Err(Offline) })
    }
}
struct Real;
impl Outside for Real {
    fn now(&self) -> i64 {
        clock()
    }
    fn random(&self, out: &mut [u8]) {
        entropy(out);
    }
    fn sleep(&self, _: u64) -> Later<'_, ()> {
        Box::pin(async {})
    }
    fn offload(&self, work: Box<dyn FnOnce() + Send>) -> Later<'_, ()> {
        work();
        Box::pin(async {})
    }
}
/// 待つところのない仕事を、終わりまで動かす
fn now<T>(work: impl Future<Output = T>) -> T {
    match pin!(work).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("待つところはないはず"),
    }
}

fn hold(cloud: &Cloud) {
    let (mut count, mut size) = (0, 0);
    let each = |h: Held| {
        count += 1;
        size += h.data.len();
        if count == 100 {
            println!("{size}");
            let _ = std::io::stdin().read(&mut [0]);
        }
    };
    cloud.each_held(None, each).expect("読む");
}

/// 写しを作る所にファイルを置いて、そのフォルダを出す。標準入力が閉じたら、まだあるかを出して終わる
fn staging(cloud: &Cloud) {
    let dir = now(cloud.staging()).expect("作る");
    std::fs::write(dir.join("copy"), "SECRET").expect("書く");
    println!("{}", dir.display());
    let _ = std::io::stdin().read(&mut [0]);
    println!("{}", std::fs::read(dir.join("copy")).is_ok());
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("フォルダ");
    let what = args.next().expect("回数か、すること");
    let store = Rc::new(Store::open(Path::new(&dir)).expect("開く"));
    let cloud = now(Cloud::open(store, Rc::new(Fake), Rc::new(Real), Options { merge_ms: 0, ..Options::default() })).expect("開く");
    match what.as_str() {
        "forget" => return println!("{:?}", now(cloud.forget()).expect("消す")),
        "held" => return hold(&cloud),
        "staging" => return staging(&cloud),
        _ => {}
    }
    let count: u64 = what.parse().expect("回数");
    if cloud.person().is_none() {
        now(cloud.register("x", "x")).expect("登録");
    }
    let from = cloud.pending_count().expect("数") as u64;
    let group = match cloud.groups("notes").expect("まとまり").first() {
        Some(g) => g.group.clone(),
        None => now(cloud.write(|w| w.create_group("notes", Scope::Private))).expect("作る"),
    };
    let mut out = std::io::stdout().lock();
    if let Some(size) = args.next().and_then(|n| n.parse().ok()) {
        for n in 0..count {
            let letter = b'a' + (n % 26) as u8;
            let id = now(cloud.add_file(&group, std::io::repeat(letter).take(size))).expect("足す");
            writeln!(out, "{id} {}", char::from(letter)).and_then(|()| out.flush()).expect("出す");
        }
        return;
    }
    for n in from..from + count {
        now(cloud.write(|w| {
            w.put(&group, &format!("a{n}"), &n.to_string(), &[]);
            w.put(&group, &format!("b{n}"), &n.to_string(), &[]);
        }))
        .expect("書く");
        writeln!(out, "{n}").and_then(|()| out.flush()).expect("出す");
    }
}

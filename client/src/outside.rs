//! 部品の外にあるもの。通信、時計、乱数、時間のかかる読み書き

use std::pin::Pin;

use tokio::sync::oneshot;

use crate::bodies::Body;
use crate::error::{Code, Result};

/// あとで分かる結果。どの実行環境でも動くように、`Send` は求めない
pub type Later<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// 返事が来なかった。届いたかどうかは分からない
#[derive(Debug)]
pub struct Offline;

pub struct Reply {
    pub status: u16,
    pub body: String,
    /// 401 のときの、サーバーの目印（`x-eiscloud`）
    pub server: Option<String>,
}

/// 送る部分
pub struct PartInfo<'a> {
    pub group: &'a str,
    pub id: &'a str,
    /// 何番目の部分か
    pub part: usize,
    pub hash: &'a str,
}
/// 受け取るファイル
pub struct Wanted<'a> {
    pub group: &'a str,
    pub id: &'a str,
    pub hash: &'a str,
}
pub struct Received {
    pub status: u16,
    /// 受け取れないときは、ない
    pub body: Option<Box<dyn Incoming>>,
}
/// 届いた順に、少しずつ取り出す
pub trait Incoming {
    /// 終わりなら None
    fn next(&mut self) -> Later<'_, std::result::Result<Option<Vec<u8>>, Offline>>;
}

/// サーバーとのやりとり。どれも、待つのをやめたら、通信もやめる
pub trait Net {
    /// JSON を送って、JSON を受け取る
    fn call<'a>(&'a self, path: &'a str, key: Option<&'a str>, body: String) -> Later<'a, std::result::Result<Reply, Offline>>;
    /// ファイルの1つの部分を送る。sent には、この部分のうち送れた量を渡す
    fn send<'a>(
        &'a self,
        key: &'a str,
        part: PartInfo<'a>,
        body: Body,
        sent: &'a dyn Fn(u64),
    ) -> Later<'a, std::result::Result<Reply, Offline>>;
    /// from バイト目から終わりまで
    fn receive<'a>(&'a self, key: &'a str, file: Wanted<'a>, from: u64) -> Later<'a, std::result::Result<Received, Offline>>;
}

pub trait Outside {
    /// 時刻（ミリ秒）
    fn now(&self) -> i64;
    fn random(&self, out: &mut [u8]);
    fn sleep(&self, ms: u64) -> Later<'_, ()>;
    /// ファイルの読み書きのような、時間のかかる仕事を、別のスレッドでする。待つのをやめても、仕事は終わりまで動いてよい
    fn offload(&self, work: Box<dyn FnOnce() + Send>) -> Later<'_, ()>;
}

/// 本物の時計
pub fn clock() -> i64 {
    let past = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    i64::try_from(past.as_millis()).unwrap_or(i64::MAX)
}
/// 本物の乱数
pub fn entropy(out: &mut [u8]) {
    // 乱数が取れないまま、ほかの人に当てられる ID を作らない
    getrandom::fill(out).expect("random");
}

/// 端末が作る ID。32 文字の16進
pub(crate) fn new_id(outside: &dyn Outside) -> String {
    let mut bytes = [0; 16];
    outside.random(&mut bytes);
    hex(&bytes)
}
/// 0 以上 1 未満
pub(crate) fn chance(outside: &dyn Outside) -> f64 {
    let mut bytes = [0; 4];
    outside.random(&mut bytes);
    f64::from(u32::from_le_bytes(bytes)) / 4_294_967_296.0
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
/// 別のスレッドでして、結果を受け取る
pub(crate) async fn away<T: Send + 'static>(outside: &dyn Outside, work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    let (tell, wait) = oneshot::channel();
    let work = move || {
        let _ = tell.send(work());
    };
    outside.offload(Box::new(work)).await;
    Ok(wait.await.map_err(|_| Code::Local)?)
}

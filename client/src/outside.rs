//! 部品の外にあるもの。通信、時計、乱数

use std::pin::Pin;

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

/// サーバーとのやりとり
pub trait Net {
    /// JSON を送って、JSON を受け取る
    fn call<'a>(&'a self, path: &'a str, key: Option<&'a str>, body: String) -> Later<'a, Result<Reply, Offline>>;
}

pub trait Outside {
    /// 時刻（ミリ秒）
    fn now(&self) -> i64;
    fn random(&self, out: &mut [u8]);
}

/// ふだん使う、本物の時計と乱数
pub struct Real;
impl Outside for Real {
    fn now(&self) -> i64 {
        let past = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        i64::try_from(past.as_millis()).unwrap_or(i64::MAX)
    }
    fn random(&self, out: &mut [u8]) {
        // 乱数が取れないまま、ほかの人に当てられる ID を作らない
        getrandom::fill(out).expect("random");
    }
}

/// 端末が作る ID。32 文字の16進
pub(crate) fn new_id(outside: &dyn Outside) -> String {
    let mut bytes = [0; 16];
    outside.random(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

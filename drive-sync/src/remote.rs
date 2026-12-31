//! サーバーの口。本物の通信（`client/`）は、次の部品でこの後ろに置く。

use std::io;
use std::path::{Path, PathBuf};

use eisdrive::Hash;
use eisdrive::state::{Blob, Server};
use eisdrive_store::Area;

/// [`Remote::fetch`] の返事
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Fetched {
    /// 届いた中身がある、手元の一時ファイル
    Ready(PathBuf),
    /// 取っている途中
    Busy,
    /// 取れない
    Failed,
}

/// サーバーと、そこへの送信待ち。どれも、通信を待たずに返る。
///
/// **送れなかった分**（容量や上限で断られ、送信待ちから外れたもの）は、[`Remote::state`] で
/// [`eisdrive::state::There::Strange`] として返す。前の版が見えていると「前の版に戻された」と読んで、
/// 本人の新しい中身を上書きするため。
///
/// [`Remote::put`] と [`Remote::delete`] で受けたものは、落ちても残り、次の `state` と `version` に入る。
pub trait Remote {
    /// 同期が最後まで終わったときの姿に、まだ送っていない自分の分を重ねたもの。終わっていなければ None
    fn state(&mut self, area: Area) -> io::Result<Option<Server>>;
    /// いまの版。件がないか、消えていれば None
    fn version(&mut self, area: Area, id: &str) -> io::Result<Option<String>>;
    /// 送るファイルの写しを作る場所。まだ何もない道で返す
    fn spool(&mut self, area: Area) -> io::Result<PathBuf>;
    /// 書き切った写しを渡して、ファイルの ID をもらう。渡すと、写しは相手のものになる
    fn upload(&mut self, area: Area, copy: &Path, hash: Hash, size: u64) -> io::Result<String>;
    /// いまの版が `ver` と同じときだけ、送信待ちに入れる（None は、件がないか、消えているとき）。違えば false。
    /// `file` は、この版が使うファイル。ハッシュと大きさも、呼ぶ側が知っている正しいものを渡す
    /// （相手は、手元の記録から引けないことがある）
    fn put(&mut self, area: Area, id: &str, data: &str, file: Option<&Blob>, ver: Option<&str>) -> io::Result<bool>;
    /// いまの版が `ver` と同じときだけ、削除を送信待ちに入れる。`mark` は、削除の番号にする。違えば false
    fn delete(&mut self, area: Area, id: &str, ver: &str, mark: &str) -> io::Result<bool>;
    /// 中身を手元の一時ファイルにする。待たない
    fn fetch(&mut self, area: Area, id: &str, blob: &Blob) -> io::Result<Fetched>;
    /// [`Fetched::Ready`] の一時ファイルを使い終えた
    fn release(&mut self, area: Area, path: &Path) -> io::Result<()>;
}

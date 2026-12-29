//! OS とアプリに頼む口。ここでは、名前と約束だけを決める。中身は、次の部品と、OS ごとの部分で作る。

use crate::Hash;
use crate::gate::{Answer, Question, Root};
use crate::state::{Scan, Stat};
use std::io;
use std::path::{Path, PathBuf};

/// そろえるフォルダ。`.eisdrive/` の外のものを消す口は、ない
pub trait Disk {
    fn root(&self) -> io::Result<Root>;
    /// リンクはたどらない。読めない所は、`unread` にして続ける。
    /// 中のフォルダのディスクの番号が、そろえるフォルダと違えば、それも `unread` にする（中に別のディスクをつないである）
    fn scan(&self) -> io::Result<Scan>;
    /// 読む前とあとで姿が違えば None
    fn hash(&self, path: &Path) -> io::Result<Option<(Hash, Stat)>>;
    /// 書き終えた `new` を置く。`new` は、毎回新しく作る（前のものを使い回すと、写している人に混ざった中身が渡る）。行き先に何かあれば、置かずに失敗する
    fn place(&self, new: &Path, to: &Path) -> io::Result<Stat>;
    /// 2つを入れ替える。`new` に出てきた、前のものの姿を返す
    fn swap(&self, new: &Path, to: &Path) -> io::Result<Stat>;
    /// 名前を変える。行き先に別のものがあれば、変えずに失敗する。大文字小文字や濁点の表し方だけの変更も、この1回でする
    fn rename(&self, from: &Path, to: &Path) -> io::Result<Stat>;
    /// 場所を増やさない写し。できない OS かディスクなら None。先に開いてから写す。
    /// 道の名前で写すと、置き換えの最中に「ない」と返ることがある。「ない」を、本人が消したとは読まない
    fn clone_file(&self, from: &Path, to: &Path) -> io::Result<Option<Stat>>;
}

/// ゴミ箱。失敗でも、元がもうないことがある。使う側は、失敗のあとに元の道を見直す
pub trait Bin {
    /// 移した先を返す。同じ名前があると、名前が変わる。ゴミ箱の中を探して見つける作りにはしない
    fn put(&self, path: &Path) -> io::Result<PathBuf>;
}

/// 本人に聞く口。画面は、開き直しても同じ質問を出せるように、いつでも `show` し直せる
pub trait Ask {
    /// 画面に出す数は、質問の `ids` と同じにする。番号が替わったら、出し直す（前の番号への答えは、効かない）
    fn show(&self, questions: &[&Question]);
    /// 届いた答え。質問の番号と一緒に
    fn answers(&self) -> Vec<(u64, Answer)>;
}

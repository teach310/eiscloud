//! OS とアプリに頼む口。ここでは、名前と約束だけを決める。中身は、次の部品と、OS ごとの部分で作る。

use crate::Hash;
use crate::gate::{Answer, Question, Root};
use crate::state::{Scan, Sort, Stat};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// `.eisdrive/` の中の置き場。消せるのは、この中の名前だけ
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// 書きかけ。控えの記録にないものは、消してよい
    New,
    /// 入れ替えて出てきたもの。記録になくても、勝手には消さない
    Old,
}

/// そろえるフォルダ。`.eisdrive/` の外のものを消す口は、空のフォルダを消す [`Disk::remove_empty_dir`] だけ。上書きする口は、印の [`Disk::put_mark`] だけ。
/// 道は、そろえるフォルダからの相対だけ。`..`、絶対の道、途中がリンクや別のディスクの道は、断る
pub trait Disk {
    fn root(&self) -> io::Result<Root>;
    /// 1つのものの種類と姿。なければ None。途中に、ないフォルダがあるときも None
    fn stat(&self, path: &Path) -> io::Result<Option<(Sort, Stat)>>;
    /// フォルダの中の名前。読めないか、別のディスクなら None
    fn list(&self, dir: &Path) -> io::Result<Option<Vec<OsString>>>;
    /// リンクはたどらない。読めない所は、`unread` にして続ける。
    /// 中のフォルダのディスクの番号が、そろえるフォルダと違えば、それも `unread` にする（中に別のディスクをつないである）
    fn scan(&self) -> io::Result<Scan>;
    /// 読む前とあとで姿が違えば None
    fn hash(&self, path: &Path) -> io::Result<Option<(Hash, Stat)>>;
    /// 本人のふつうのファイルを、読むためだけに開く。開き方は [`Disk::hash`] と同じで、リンクはたどらない。
    /// 読む間に変わることがあるので、読んだ側が、中身と姿を確認する
    fn read(&self, path: &Path) -> io::Result<Box<dyn io::Read>>;
    /// `.eisdrive/` と、その中の置き場を作る。あれば、そのまま使う
    fn prepare(&self) -> io::Result<()>;
    /// `.eisdrive/new` に書き終えた `new` を、印（`.eisdrive/id`）に付け替えて書き切る。前の印は上書きする。
    /// 上書きするのは、この印だけ
    fn put_mark(&self, new: &Path) -> io::Result<()>;
    /// `.eisdrive/` の中に、新しいファイルを作って `from` を書き、更新時刻と実行の印を付けて、書き切る。もうあれば失敗する。
    /// 本人だけが読める権限で作る。途中で失敗したら、作ったファイルは消す
    fn create(&self, new: &Path, from: &mut dyn io::Read, mtime: i64, exec: bool) -> io::Result<(Hash, Stat)>;
    /// `new` の権限を `like` に合わせる（実行の印は `exec`）。替えたときに、本人が狭めた権限を広げない
    fn keep_mode(&self, new: &Path, like: &Path, exec: bool) -> io::Result<()>;
    /// ふつうのファイルを開き、番号と中身が同じなら、開いたファイルに対して実行の印を変えて、書き切る。
    /// 違えば、何も変えずに None
    fn set_exec(&self, path: &Path, ino: u64, hash: Hash, exec: bool) -> io::Result<Option<Stat>>;
    /// 本人のもの2つを入れ替える。片方がもう片方の中にあれば、できない
    fn exchange(&self, a: &Path, b: &Path) -> io::Result<()>;
    /// フォルダを1つ作る。もうあれば失敗する
    fn make_dir(&self, path: &Path) -> io::Result<Stat>;
    /// `.eisdrive/` の中の1つを消す。フォルダは消さない
    fn discard(&self, part: Part, name: &str) -> io::Result<()>;
    /// フォルダの中の名前の変更を、書き切る
    fn sync(&self, dir: &Path) -> io::Result<()>;
    /// ゴミ箱へ渡すための、全部の道。途中にリンクがあれば失敗する
    fn full(&self, path: &Path) -> io::Result<PathBuf>;
    /// 書き終えた `new` を置く。`new` は、毎回新しく作る（前のものを使い回すと、写している人に混ざった中身が渡る）。行き先に何かあれば、置かずに失敗する
    fn place(&self, new: &Path, to: &Path) -> io::Result<Stat>;
    /// 2つを入れ替える。`new` に出てきた、前のものの姿を返す
    fn swap(&self, new: &Path, to: &Path) -> io::Result<Stat>;
    /// 名前を変える。行き先に別のものがあれば、変えずに失敗する。大文字小文字や濁点の表し方だけの変更も、この1回でする。
    /// 本人のものどうしか、`.eisdrive/` の置き場どうしだけ
    fn rename(&self, from: &Path, to: &Path) -> io::Result<Stat>;
    /// 場所を増やさない写し。`to` は `.eisdrive/` の置き場。できない OS かディスクなら None。先に開いてから写す。
    /// 道の名前で写すと、置き換えの最中に「ない」と返ることがある。「ない」を、本人が消したとは読まない
    fn clone_file(&self, from: &Path, to: &Path) -> io::Result<Option<Stat>>;
    /// 本人のもの1つを、`.eisdrive/old/` の置き場へ移す（オフのフォルダを外すとき）。行き先に何かあれば、移さずに失敗する
    fn set_aside(&self, path: &Path, old: &Path) -> io::Result<()>;
    /// 本人のフォルダを1つ、空のときだけ消す。空でなければ失敗する。中のものを消す口ではない
    fn remove_empty_dir(&self, path: &Path) -> io::Result<()>;
}

/// ゴミ箱。失敗でも、元がもうないことがある。使う側は、失敗のあとに元の道を見直す。渡すのは [`Disk::full`] の道
pub trait Bin {
    /// 移した先を返す。同じ名前があると、名前が変わる。ゴミ箱の中を探して見つける作りにはしない
    fn put(&self, path: &Path) -> io::Result<PathBuf>;
}

/// 本人に聞く口。画面は、開き直しても同じ質問を出せるように、いつでも `show` し直せる
pub trait Ask {
    /// 画面に出す数は、質問の `ids` と同じにする。番号が替わったら、出し直す（前の番号への答えは、効かない）
    fn show(&self, questions: &[&Question]);
    /// 届いた答え。質問の番号と一緒に。
    /// 取り出した答えは同じ番号では二度と届かないので、受けた側が Gate に渡すまでなくさない
    fn answers(&self) -> Vec<(u64, Answer)>;
}

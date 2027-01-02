//! フォルダに書く手順。1つの動きごとに、
//!
//! 1. 「これからすること」を記録に書く
//! 2. 直前に、あるはずのものと同じかを見る。違えば、触らずに [`Outcome::Differs`]
//! 3. 動かす
//! 4. 呼ぶ側が控えを進めてから、記録を消す（[`Writer::finish`]）
//!
//! 途中で落ちたら、次に開いたときに [`Writer::recover`] が、残った記録を見て続きを決める。
//!
//! 本人のものがフォルダから出る道は、ゴミ箱と、オフのフォルダを外すときの `old/` への移動だけ
//! （消すのは、空のフォルダと、送らない名前のファイル）。`new/` にあるのは、いつも自分で書いたものだけで、
//! 本人のものが出てくるかもしれない入れ替えは `old/` でする。

use crate::local::{OWN, own};
use eisdrive::Hash;
use eisdrive::name::{ignored, key};
use eisdrive::plan::Before;
use eisdrive::ports::{Bin, Disk, Part};
use eisdrive::state::{Sort, Stat};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// `old/` のものを片づけるまで待つ時間（ミリ秒）
pub const KEEP_OLD: i64 = 600_000;

/// `new/` に書き終えたファイル
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Staged {
    pub name: String,
    pub hash: Hash,
    pub stat: Stat,
    pub exec: bool,
}

/// これからすること
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Step {
    Place {
        file: Staged,
        to: PathBuf,
    },
    Replace {
        file: Staged,
        to: PathBuf,
        before: Before,
    },
    Move {
        from: PathBuf,
        to: PathBuf,
        before: Before,
    },
    /// 互いの場所へ動く2つの入れ替え。`from` のものが `to` へ、`to` のもの（`other`）が `from` へ
    Swap {
        from: PathBuf,
        to: PathBuf,
        before: Before,
        other: Before,
        other_note: String,
    },
    /// 実行の印だけを変える
    Mode {
        to: PathBuf,
        exec: bool,
        before: Before,
    },
    /// `old/` の `name` を、別の名前でフォルダに戻す
    Restore {
        name: String,
        ino: u64,
        hash: Option<Hash>,
        to: PathBuf,
    },
    MakeDir {
        to: PathBuf,
    },
    /// `all` は、`path` と、その中の全部
    Trash {
        path: PathBuf,
        all: Vec<(PathBuf, Before)>,
    },
    /// オフのフォルダのファイルを外す：`path` を `old/` の `name` へ移す
    SetAside {
        path: PathBuf,
        before: Before,
        name: String,
    },
    /// 外すフォルダに残った、送らない名前のファイル：`old/` の `name` へ移して、すぐ消す
    Junk {
        path: PathBuf,
        name: String,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Record {
    /// 呼ぶ側の覚え書き（どの件の、どの控えにするか）。ここでは読まない
    pub note: String,
    pub step: Step,
}

/// 「これからすること」の記録。どれも、返る前に書き切る
pub trait Journal {
    fn put(&mut self, record: &Record) -> io::Result<u64>;
    fn done(&mut self, no: u64) -> io::Result<()>;
    /// 残っているもの。古い順
    fn open(&self) -> io::Result<Vec<(u64, Record)>>;
}

/// `.eisdrive/old/` に残した、入れ替えて出てきたもの
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Old {
    pub name: String,
    /// 中身。ふつうのファイルでないか、書いている途中で読めなければ None
    pub hash: Option<Hash>,
    pub stat: Stat,
}
impl Old {
    pub fn path(&self) -> PathBuf {
        own(Part::Old, &self.name)
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Did {
    /// 記録の番号。控えを進めたら [`Writer::finish`]
    pub no: u64,
    /// 置いた、動かした、作ったものの、いまの姿。本人が消した、替えたと分かれば None のことがある
    /// （替えたときの「置いた」は、書いたもののままでなければ None）
    pub stat: Option<Stat>,
    /// 置いた、動かしたもの（`stat`）が、書いたもの、あるはずのものと違う。本人の直しとして扱う。
    /// 替えたときは、`stat` ではなく、出てきた古いもの（`old`）が控えの前のものと違う、という意味だけ
    pub changed: bool,
    pub old: Option<Old>,
    /// ゴミ箱の中の場所
    pub trashed: Option<PathBuf>,
    /// 入れ替えで、一緒に動いたもう1つ（[`Step::Swap`] の `from` に来たもの）
    pub other: Option<Other>,
}

impl Did {
    fn new(no: u64, stat: Option<Stat>) -> Did {
        Did { no, stat, changed: false, old: None, trashed: None, other: None }
    }
}

/// 入れ替えのもう1つ。`stat` と `changed` は [`Did`] と同じ
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Other {
    pub stat: Option<Stat>,
    pub changed: bool,
}

/// しなかったが、`.eisdrive/old/` に本人のものかもしれないものが残った
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Kept {
    /// 記録の番号。`old` を控えに入れたら [`Writer::finish`]
    pub no: u64,
    pub old: Old,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Outcome {
    Done(Did),
    /// あるはずのものと違った。見直して決め直す。`Some` なら、`old/` に残ったものがあるので、控えに入れる
    Differs(Option<Kept>),
}

/// 開き直したときの、残っていた記録の行き先。どれも、控えに入れてから [`Writer::finish`]
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Next {
    /// 済んでいたか、続きをした
    Done(Did),
    /// 入れ替えで本人のリンクやフォルダが出てきたので、元に戻した。`Some` は、`old/` に残ったもの
    Restored(Option<Old>),
    /// していない。見直して決め直す。`Some` は、`old/` に残ったもの
    Redecide(Option<Old>),
}

/// 開き直した結果
#[derive(Debug, Default)]
pub struct Recovered {
    /// 残っていた記録ごとの行き先。古い順
    pub next: Vec<(u64, Record, Next)>,
    /// エラーになって、行き先を決められなかった記録。残っているので、次の開き直しでもう一度試す
    pub failed: Vec<(u64, Record, io::Error)>,
    /// `new/` を片づけるときの、はじめのエラー
    pub cleanup: Option<io::Error>,
}

/// まとめてする名前の変更の1つ
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Shift {
    /// 呼ぶ側の覚え書き（[`Record::note`]）
    pub note: String,
    /// いまの道
    pub from: PathBuf,
    /// 全部を動かし終わったあとの道。一緒に動くフォルダの中なら、そのフォルダの新しい道から書く
    pub to: PathBuf,
    pub before: Before,
}

/// まとめてする名前の変更。[`Writer::next_move`] で、1手ずつ進める
#[derive(Debug)]
pub struct Moves {
    list: Vec<Shift>,
    /// いまの道
    at: Vec<PathBuf>,
    pending: Vec<bool>,
    stuck: Vec<usize>,
}

impl Moves {
    /// 行き先は、大文字小文字をそろえても、重ならないこと
    pub fn new(list: Vec<Shift>) -> Moves {
        let at = list.iter().map(|s| s.from.clone()).collect();
        Moves { pending: vec![true; list.len()], at, list, stuck: Vec::new() }
    }
    /// しなかった、できなかったもの（`list` の番号）。見直して決め直す。
    /// 一緒に動くフォルダが動けず、行き先に着いていない子も入る
    pub fn stuck(&self) -> &[usize] {
        &self.stuck
    }
    /// いまの道。入れ替えで、行き先でない所へ出たままのものもある
    pub fn at(&self, item: usize) -> &Path {
        &self.at[item]
    }
    /// 行き先の、いまの道。行き先のフォルダが一緒に動くものなら、そのフォルダがいまある所の中で、その番号も返す
    fn dest(&self, item: usize) -> (PathBuf, Option<usize>) {
        let to = &self.list[item].to;
        let (Some(up), Some(name)) = (to.parent(), to.file_name()) else { return (to.clone(), None) };
        // いちばん深いものから
        let moved = self.list.iter().enumerate().filter(|(_, s)| up.starts_with(&s.to)).max_by_key(|(_, s)| s.to.components().count());
        match moved {
            Some((i, s)) => (join(&self.at[i], up.strip_prefix(&s.to).expect("いま見た")).join(name), Some(i)),
            None => (to.clone(), None),
        }
    }
    /// `a` が `b` に移った（`swapped` なら、`b` も `a` に）。中にあるものの道も変わる
    fn moved(&mut self, a: &Path, b: &Path, swapped: bool) {
        for at in &mut self.at {
            if let Ok(rest) = at.strip_prefix(a) {
                *at = join(b, rest);
            } else if swapped && let Ok(rest) = at.strip_prefix(b) {
                *at = join(a, rest);
            }
        }
    }
    fn give_up(&mut self, item: usize) {
        if std::mem::take(&mut self.pending[item]) {
            self.stuck.push(item);
        }
    }
}

/// [`Writer::next_move`] の1手
#[derive(Debug)]
pub struct Turn {
    /// この手に関わったもの（`list` の番号）。入れ替えは2つで、順は [`Step::Swap`] の `from`、`other`
    pub items: Vec<usize>,
    pub outcome: Outcome,
}

/// `.eisdrive/id` を書いた結果
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Marked {
    Written,
    /// ほかの端末のフォルダか、分からない形の `.eisdrive/` がある。何も触っていない。番号が読めれば入る
    Other(Option<u64>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Swept {
    /// まだ10分たっていない
    Wait,
    Removed,
    /// もうない
    Gone,
    /// サーバーにある中身と違うか、そのあと触られた。消さない
    Kept,
}

/// [`Writer::remove_folder`] の結果
#[derive(Debug)]
pub enum Removal {
    Removed,
    /// 消さなかった（本人のものがある、替えられた）
    Differs,
    /// 直前に本人が替えたものが `old/` に残った。呼ぶ側が控えに入れてから、記録を消す
    Kept(Kept, PathBuf),
}

pub struct Writer<'a, D: Disk, J: Journal, B: Bin> {
    pub disk: &'a D,
    pub journal: &'a mut J,
    pub bin: &'a B,
}

/// 替えた結果。しなかったときは、`old/` に残ったもの
type Swapped = Result<Did, Option<Old>>;

/// 空の `rest` を足して、終わりに `/` が付かないように
fn join(path: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() { path.into() } else { path.join(rest) }
}

/// `waits[i]` は、`i` が空くのを待っている相手。輪があれば、その中の隣り合う2つ。
/// 輪でない待ち（行き先に、動けないものがある）は、入れ替えない
fn ring(waits: &[Option<usize>]) -> Option<(usize, usize)> {
    (0..waits.len()).find_map(|start| {
        let mut seen = vec![false; waits.len()];
        let mut i = start;
        loop {
            seen[i] = true;
            let j = waits[i]?;
            if seen[j] {
                return Some((i, j));
            }
            i = j;
        }
    })
}

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new(""))
}

/// 「行き先がふさがっている」「もうない」「途中がリンクに替わった」。動かしていないので、決め直せばよい
fn moved_away(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(e.kind(), AlreadyExists | NotFound | NotADirectory | DirectoryNotEmpty | CrossesDevices)
}

fn random() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("乱数を作れない"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// ctime は、名前を変えただけでも進むので、比べない
fn same_but_ctime(a: Stat, b: Stat) -> bool {
    (a.ino, a.size, a.mtime) == (b.ino, b.size, b.mtime)
}

impl<D: Disk, J: Journal, B: Bin> Writer<'_, D, J, B> {
    /// 中身を `new/` に書き切る。`want` と違えば、置かない
    pub fn stage(&mut self, from: &mut dyn Read, want: Hash, mtime: i64, exec: bool) -> io::Result<Staged> {
        let name = random()?;
        let path = own(Part::New, &name);
        // 作れなかった、書けなかったときの片づけは、`create` が自分で作ったと分かる所でする
        let (hash, stat) = self.disk.create(&path, from, mtime, exec)?;
        if hash == want {
            return Ok(Staged { name, hash, stat, exec });
        }
        self.disk.discard(Part::New, &name)?;
        Err(io::Error::new(io::ErrorKind::InvalidData, "受け取った中身が違う"))
    }

    /// 本人のフォルダの書き切り。もう本人がなくしたか替えたフォルダは、そのままにする
    fn flush(&self, dir: &Path) -> io::Result<()> {
        match self.disk.sync(dir) {
            Err(e) if moved_away(&e) => Ok(()),
            done => done,
        }
    }

    /// ファイルの中身。読む直前に本人が消したか、ほかのものに替えたなら None
    fn content(&self, path: &Path) -> io::Result<Option<(Hash, Stat)>> {
        self.disk.hash(path).or_else(|e| match self.look(path) {
            Ok(Some((Sort::File, _))) | Err(_) => Err(e),
            Ok(_) => Ok(None),
        })
    }

    pub fn finish(&mut self, no: u64) -> io::Result<()> {
        self.journal.done(no)
    }

    fn record(&mut self, note: &str, step: Step) -> io::Result<u64> {
        self.journal.put(&Record { note: note.into(), step })
    }

    /// `left` があれば、呼ぶ側が控えに入れるまで、記録を残す
    fn differs(&mut self, no: u64, left: Option<Old>) -> io::Result<Outcome> {
        if left.is_none() {
            self.finish(no)?;
        }
        Ok(Outcome::Differs(left.map(|old| Kept { no, old })))
    }

    /// 自分で書いたものだと確かめられたら消す。違っていたら（だれかが書いた、替えた）、そのまま残し、
    /// `old/` のものなら返す。呼ぶ側は、必ず伝える
    fn drop_ours(&mut self, part: Part, file: &Staged) -> io::Result<Option<Old>> {
        let path = own(part, &file.name);
        if self.ready(&path, file)? {
            self.disk.discard(part, &file.name)?;
            return Ok(None);
        }
        if part == Part::New {
            return Ok(None);
        }
        self.kept(&file.name)
    }

    /// `old/` のいまの姿。なければ None
    fn kept(&self, name: &str) -> io::Result<Option<Old>> {
        let path = own(Part::Old, name);
        let Some((sort, _)) = self.disk.stat(&path)? else { return Ok(None) };
        let hash = if sort == Sort::File { self.content(&path)?.map(|(hash, _)| hash) } else { None };
        Ok(self.disk.stat(&path)?.map(|(_, stat)| Old { name: name.into(), hash, stat }))
    }

    /// あるはずのものか。フォルダは番号だけ、ほかは姿と、分かれば中身
    fn matches(&self, path: &Path, before: &Before) -> io::Result<bool> {
        let found = match self.disk.stat(path) {
            Ok(found) => found,
            Err(e) if moved_away(&e) => return Ok(false),
            Err(e) => return Err(e),
        };
        let Some((sort, stat)) = found else { return Ok(false) };
        Ok(match (sort, before.hash) {
            (Sort::Dir, None) => stat.ino == before.stat.ino,
            (Sort::Dir, Some(_)) => false,
            (_, None) => stat == before.stat,
            (Sort::File, Some(want)) => stat == before.stat && self.content(path)?.is_some_and(|got| got == (want, stat)),
            (_, Some(_)) => false,
        })
    }

    /// 新しく置く。行き先に何かあれば置かない
    pub fn place(&mut self, note: &str, file: Staged, to: &Path) -> io::Result<Outcome> {
        let no = self.record(note, Step::Place { file: file.clone(), to: to.into() })?;
        match self.put_new(no, &file, to)? {
            Some(did) => Ok(Outcome::Done(did)),
            None => self.differs(no, None),
        }
    }

    /// 置けなければ、書いたものを片づけて None
    fn put_new(&mut self, no: u64, file: &Staged, to: &Path) -> io::Result<Option<Did>> {
        let from = own(Part::New, &file.name);
        match self.disk.place(&from, to) {
            Ok(stat) => {
                self.flush(parent(to))?;
                self.disk.sync(parent(&from))?;
                // 付け替えのあと、姿を取る前に本人が替えた、直したかもしれない。中身は読み直さない（大きいファイルを2度読まない）
                Ok(Some(Did { changed: !same_but_ctime(stat, file.stat), ..Did::new(no, Some(stat)) }))
            }
            Err(e) if moved_away(&e) => self.drop_ours(Part::New, file).map(|_| None),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                self.drop_ours(Part::New, file)?;
                self.finish(no)?;
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    /// 中身を入れ替える。古いほうは `old/` に残る
    pub fn replace(&mut self, note: &str, file: Staged, to: &Path, before: Before) -> io::Result<Outcome> {
        let no = self.record(note, Step::Replace { file: file.clone(), to: to.into(), before })?;
        match self.exchange(no, &file, to, &before)? {
            Ok(did) => Ok(Outcome::Done(did)),
            Err(left) => self.differs(no, left),
        }
    }

    /// `new/` のものを `old/` へ移してから、`to` と入れ替える。しなかったら、書いたものを片づける
    fn exchange(&mut self, no: u64, file: &Staged, to: &Path, before: &Before) -> io::Result<Swapped> {
        let (fresh, spare) = (own(Part::New, &file.name), own(Part::Old, &file.name));
        let part = if self.disk.stat(&spare)?.is_some() { Part::Old } else { Part::New };
        if before.hash.is_none() || !self.matches(to, before)? {
            return self.drop_ours(part, file).map(Err);
        }
        let swapped = (|| {
            if part == Part::New {
                match self.disk.keep_mode(&fresh, to, file.exec) {
                    Err(e) if moved_away(&e) => return Ok(false),
                    done => done?,
                }
                self.disk.rename(&fresh, &spare)?;
                self.disk.sync(parent(&spare))?;
                self.disk.sync(parent(&fresh))?;
                // 準備の間に、本人が直していないか、もう一度見る
                if !self.matches(to, before)? {
                    return Ok(false);
                }
            }
            // `old/` にあるのが、自分の書いたもののままか。違うものは、本人の場所へ入れない
            if !self.ready(&spare, file)? {
                return Ok(false);
            }
            match self.disk.swap(&spare, to) {
                Ok(_) => Ok(true),
                Err(e) if moved_away(&e) => Ok(false),
                Err(e) => Err(e),
            }
        })();
        let part = if self.disk.stat(&spare)?.is_some() { Part::Old } else { Part::New };
        match swapped {
            Ok(true) => self.after_swap(no, file, to, before, false),
            Ok(false) => self.drop_ours(part, file).map(Err),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                // `old/` に何か残ったら、記録を残す。開き直したときに伝える
                if self.drop_ours(part, file)?.is_none() {
                    self.finish(no)?;
                }
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    /// 入れ替えたあと。出てきた古いほうを見る。リンクやフォルダなら、入れ替え直す。
    /// `reread` は、開き直したとき。置いたものが直されたかもしれないので、中身も読む
    fn after_swap(&mut self, no: u64, file: &Staged, to: &Path, before: &Before, reread: bool) -> io::Result<Swapped> {
        let spare = own(Part::Old, &file.name);
        let Some((sort, _)) = self.disk.stat(&spare)? else { return Err(io::ErrorKind::NotFound.into()) };
        let placed = self.disk.stat(to).ok().flatten().map(|(_, s)| s).filter(|s| s.ino == file.stat.ino);
        if sort != Sort::File && placed.is_some() {
            match self.disk.swap(&spare, to) {
                Ok(_) => {}
                // 戻す直前に、本人が消した。出てきたものは `old/` に残るので、下で返す
                Err(e) if moved_away(&e) => {}
                Err(e) => return Err(e),
            }
            self.flush(parent(to))?;
            self.disk.sync(parent(&spare))?;
            // 戻す直前に本人が替えたり直したりしたものは、`old/` に出てくる。戻したあとに見る
            return self.drop_ours(Part::Old, file).map(Err);
        }
        let hash = if sort == Sort::File { self.content(&spare)?.map(|(hash, _)| hash) } else { None };
        let Some((_, stat)) = self.disk.stat(&spare)? else { return Err(io::ErrorKind::NotFound.into()) };
        let changed = hash != before.hash || !same_but_ctime(stat, before.stat);
        self.flush(parent(to))?;
        self.disk.sync(parent(&spare))?;
        let old = Old { name: file.name.clone(), hash, stat };
        // 返す姿は、行き先のものが、書いたもののままのときだけ
        let ours = match placed.filter(|s| same_but_ctime(*s, file.stat)) {
            Some(_) if reread => Some(self.written(to, file)?).filter(|(_, changed)| !changed).and_then(|(s, _)| s),
            ours => ours,
        };
        Ok(Ok(Did { changed, old: Some(old), ..Did::new(no, ours) }))
    }

    /// 名前を変える、動かす
    pub fn rename(&mut self, note: &str, from: &Path, to: &Path, before: Before) -> io::Result<Outcome> {
        let no = self.record(note, Step::Move { from: from.into(), to: to.into(), before })?;
        match self.shift(no, from, to, &before)? {
            Some(did) => Ok(Outcome::Done(did)),
            None => self.differs(no, None),
        }
    }

    fn shift(&mut self, no: u64, from: &Path, to: &Path, before: &Before) -> io::Result<Option<Did>> {
        if !self.matches(from, before)? {
            return Ok(None);
        }
        match self.disk.rename(from, to) {
            Ok(_) => self.arrived(no, from, to, before).map(Some),
            Err(e) if moved_away(&e) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                self.finish(no)?;
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    fn arrived(&mut self, no: u64, from: &Path, to: &Path, before: &Before) -> io::Result<Did> {
        self.flush(parent(to))?;
        self.flush(parent(from))?;
        let (stat, changed) = self.settled(to, before)?;
        Ok(Did { changed, ..Did::new(no, stat) })
    }

    /// 動かしたものの、いまの姿と、あるはずのものと違うか。
    /// 動かしたあとに本人が消したら、姿はない。動かしたことは伝える（次の見直しで、消したと分かる）
    fn settled(&self, path: &Path, before: &Before) -> io::Result<(Option<Stat>, bool)> {
        let Some((sort, stat)) = self.look(path)? else { return Ok((None, false)) };
        let changed = match (sort, before.hash) {
            (Sort::Dir, None) => stat.ino != before.stat.ino,
            (Sort::File, Some(want)) => !same_but_ctime(stat, before.stat) || self.content(path)?.is_none_or(|(got, _)| got != want),
            (_, Some(_)) => true,
            (_, None) => !same_but_ctime(stat, before.stat),
        };
        Ok((Some(stat), changed))
    }

    /// まとめてする名前の変更の、次の1手。行き先が空いたものから動かし、互いに待つ輪は、2つを入れ替えてほどく。
    /// 仮の名前は使わない。返った手は、呼ぶ側が控えを進めて [`Writer::finish`] してから、次を呼ぶ。
    /// もうできることがなければ None で、残りは [`Moves::stuck`]
    pub fn next_move(&mut self, moves: &mut Moves) -> io::Result<Option<Turn>> {
        // 行き先をふさいでいる相手。動かせるものがないときに、輪を探す
        let mut waits: Vec<Option<usize>> = vec![None; moves.list.len()];
        for i in 0..moves.list.len() {
            if !moves.pending[i] {
                continue;
            }
            let (from, (to, under), before) = (moves.at[i].clone(), moves.dest(i), moves.list[i].before);
            if from == to {
                moves.pending[i] = false;
                continue;
            }
            // 一緒に動くはずのフォルダが、本人に替えられていたら、その道にある別のものの中へは入れない
            if let Some(k) = under
                && !self.look(&moves.at[k])?.is_some_and(|(_, s)| s.ino == moves.list[k].before.stat.ino)
            {
                moves.give_up(i);
                continue;
            }
            // 自分の中へは、まだ動かせない
            if to.starts_with(&from) {
                continue;
            }
            let there = self.look(&to)?;
            // 大文字小文字だけの変更は、区別しないディスクでは、行き先に自分がいる
            if let Some((_, found)) = there
                && (found.ino != before.stat.ino || self.listed(&to)?)
            {
                waits[i] = self.partner(moves, i, &to, found.ino);
                continue;
            }
            let note = moves.list[i].note.clone();
            let outcome = self.rename(&note, &from, &to, before)?;
            match &outcome {
                Outcome::Done(did) => {
                    moves.pending[i] = false;
                    moves.moved(&from, &to, false);
                    // ctime が進むので、あとで中のものを比べるときのために、取り直す
                    if let Some(stat) = did.stat.filter(|_| !did.changed) {
                        moves.list[i].before.stat = stat;
                    }
                }
                Outcome::Differs(_) => moves.give_up(i),
            }
            return Ok(Some(Turn { items: vec![i], outcome }));
        }
        if let Some((i, j)) = ring(&waits) {
            return self.swap_pair(moves, i, j).map(Some);
        }
        // もう手がない。済んだ扱いでも、一緒に動くフォルダが動けず、行き先に着いていないものは入れる
        for i in 0..moves.list.len() {
            moves.give_up(i);
            if moves.at[i] != moves.list[i].to && !moves.stuck.contains(&i) {
                moves.stuck.push(i);
            }
        }
        Ok(None)
    }

    /// `to` をふさいでいるのが、これから動くもので、入れ替えられれば、その番号
    fn partner(&self, moves: &Moves, item: usize, to: &Path, ino: u64) -> Option<usize> {
        let name = |p: &Path| p.file_name().and_then(|n| n.to_str()).map(key);
        let from = &moves.at[item];
        (0..moves.list.len()).find(|&j| {
            let at = &moves.at[j];
            j != item
                && moves.pending[j]
                && moves.list[j].before.stat.ino == ino
                // 同じ番号（ハードリンク）どうしの入れ替えは、何も起きない
                && moves.list[item].before.stat.ino != ino
                && at.parent() == to.parent()
                && name(at) == name(to)
                && !at.starts_with(from)
                && !from.starts_with(at)
        })
    }

    fn swap_pair(&mut self, moves: &mut Moves, i: usize, j: usize) -> io::Result<Turn> {
        let (from, to) = (moves.at[i].clone(), moves.at[j].clone());
        let (before, other) = (moves.list[i].before, moves.list[j].before);
        let step = Step::Swap { from: from.clone(), to: to.clone(), before, other, other_note: moves.list[j].note.clone() };
        let note = moves.list[i].note.clone();
        let no = self.record(&note, step)?;
        let outcome = match self.trade(no, &from, &to, &before, &other)? {
            None => {
                moves.give_up(i);
                moves.give_up(j);
                self.differs(no, None)?
            }
            Some(did) => {
                moves.moved(&from, &to, true);
                // `i` が行き先の字のままでなければ、次の手で、名前の大文字小文字を直す
                if let Some(stat) = did.stat.filter(|_| !did.changed) {
                    moves.list[i].before.stat = stat;
                } else {
                    moves.give_up(i);
                }
                match did.other {
                    Some(Other { stat: Some(stat), changed: false }) => moves.list[j].before.stat = stat,
                    _ => moves.give_up(j),
                }
                for n in [i, j] {
                    if moves.at[n] == moves.dest(n).0 {
                        moves.pending[n] = false;
                    }
                }
                Outcome::Done(did)
            }
        };
        Ok(Turn { items: vec![i, j], outcome })
    }

    /// 両方が控えのとおりなら、入れ替える
    fn trade(&mut self, no: u64, from: &Path, to: &Path, before: &Before, other: &Before) -> io::Result<Option<Did>> {
        if !self.matches(from, before)? || !self.matches(to, other)? {
            return Ok(None);
        }
        match self.disk.exchange(from, to) {
            Ok(()) => self.traded(no, from, to, before, other).map(Some),
            Err(e) if moved_away(&e) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                self.finish(no)?;
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    fn traded(&mut self, no: u64, from: &Path, to: &Path, before: &Before, other: &Before) -> io::Result<Did> {
        self.flush(parent(to))?;
        self.flush(parent(from))?;
        let (stat, changed) = self.settled(to, before)?;
        let (other_stat, other_changed) = self.settled(from, other)?;
        Ok(Did { changed, other: Some(Other { stat: other_stat, changed: other_changed }), ..Did::new(no, stat) })
    }

    /// 実行の印だけを変える
    pub fn set_mode(&mut self, note: &str, to: &Path, exec: bool, before: Before) -> io::Result<Outcome> {
        let no = self.record(note, Step::Mode { to: to.into(), exec, before })?;
        let Some(hash) = before.hash else { return self.differs(no, None) };
        match self.disk.set_exec(to, before.stat.ino, hash, exec) {
            Ok(Some(stat)) => Ok(Outcome::Done(Did::new(no, Some(stat)))),
            Ok(None) => self.differs(no, None),
            Err(e) if moved_away(&e) => self.differs(no, None),
            Err(e) => Err(e),
        }
    }

    /// `old/` に残った本人の直しを、`to` の名前でフォルダに戻す。行き先に何かあれば、戻さずに `old/` に残す
    pub fn restore(&mut self, note: &str, old: &Old, to: &Path) -> io::Result<Outcome> {
        let step = Step::Restore { name: old.name.clone(), ino: old.stat.ino, hash: old.hash, to: to.into() };
        let no = self.record(note, step)?;
        match self.bring_back(no, &old.name, old.stat.ino, old.hash, to)? {
            Some(did) => Ok(Outcome::Done(did)),
            None => self.differs(no, None),
        }
    }

    fn bring_back(&mut self, no: u64, name: &str, ino: u64, hash: Option<Hash>, to: &Path) -> io::Result<Option<Did>> {
        let from = own(Part::Old, name);
        if !self.disk.stat(&from)?.is_some_and(|(_, s)| s.ino == ino) {
            return Ok(None);
        }
        match self.disk.place(&from, to) {
            Ok(_) => self.brought(no, ino, hash, to).map(Some),
            Err(e) if moved_away(&e) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                self.finish(no)?;
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    fn brought(&mut self, no: u64, ino: u64, hash: Option<Hash>, to: &Path) -> io::Result<Did> {
        self.flush(parent(to))?;
        self.disk.sync(&Path::new(OWN).join("old"))?;
        let found = self.look(to)?;
        let changed = match found {
            Some((Sort::File, s)) => s.ino != ino || self.content(to)?.map(|(got, _)| got) != hash,
            Some((_, s)) => s.ino != ino || hash.is_some(),
            None => false,
        };
        Ok(Did { changed, ..Did::new(no, found.map(|(_, s)| s)) })
    }

    /// `.eisdrive/id` に「この端末の番号 控えを進めた回数」を書く。はじめのフォルダなら `.eisdrive/` を作る。
    /// ほかの端末の印か、印が分からないのに中身がある `.eisdrive/` には、触らない
    pub fn mark(&mut self, device: u64, count: u64) -> io::Result<Marked> {
        let dir = Path::new(OWN);
        if let Some((sort, _)) = self.disk.stat(dir)? {
            if sort != Sort::Dir {
                return Ok(Marked::Other(None));
            }
            if self.disk.stat(&dir.join("id"))?.is_some() {
                match self.disk.root()?.mark {
                    Some((found, _)) if found == device => {}
                    found => return Ok(Marked::Other(found.map(|(d, _)| d))),
                }
            } else {
                // 印がないのは、作っている途中で落ちたときだけのはず。そのときは、`old/` に何もない
                let old = dir.join("old");
                if self.disk.stat(&old)?.is_some() && !self.disk.list(&old)?.is_some_and(|names| names.is_empty()) {
                    return Ok(Marked::Other(None));
                }
            }
        }
        if self.disk.stat(&dir.join("new"))?.is_none() || self.disk.stat(&dir.join("old"))?.is_none() {
            self.disk.prepare()?;
        }
        let name = random()?;
        let path = own(Part::New, &name);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        self.disk.create(&path, &mut format!("{device} {count}\n").as_bytes(), now, false)?;
        self.disk.put_mark(&path)?;
        Ok(Marked::Written)
    }

    pub fn make_dir(&mut self, note: &str, to: &Path) -> io::Result<Outcome> {
        let no = self.record(note, Step::MakeDir { to: to.into() })?;
        match self.disk.make_dir(to) {
            // 作ってから姿を取るまでに、本人が消した、フォルダでないものに替えたかもしれない
            Ok(_) => match self.look(to)? {
                Some((Sort::Dir, stat)) => Ok(Outcome::Done(Did::new(no, Some(stat)))),
                _ => self.differs(no, None),
            },
            Err(e) if moved_away(&e) => self.differs(no, None),
            Err(e) => Err(e),
        }
    }

    /// いま `path` の中にある全部。読めない所があれば false。深くても落ちないように、再帰しない
    fn collect(&self, path: &Path, out: &mut BTreeMap<PathBuf, (Sort, Stat)>) -> io::Result<bool> {
        let mut left = vec![path.to_path_buf()];
        while let Some(path) = left.pop() {
            let Some(found) = self.disk.stat(&path)? else { return Ok(false) };
            if found.0 == Sort::Dir {
                let Some(names) = self.disk.list(&path)? else { return Ok(false) };
                left.extend(names.iter().rev().map(|name| path.join(name)));
            }
            out.insert(path, found);
        }
        Ok(true)
    }

    /// 中のものが `all` とちょうど同じか
    fn untouched(&self, path: &Path, all: &[(PathBuf, Before)]) -> io::Result<bool> {
        let want: BTreeMap<&Path, &Before> = all.iter().map(|(p, b)| (p.as_path(), b)).collect();
        let listing = || -> io::Result<Option<BTreeMap<PathBuf, (Sort, Stat)>>> {
            let mut out = BTreeMap::new();
            match self.collect(path, &mut out) {
                Ok(true) => Ok(Some(out)),
                Ok(false) => Ok(None),
                Err(e) if moved_away(&e) => Ok(None),
                Err(e) => Err(e),
            }
        };
        let Some(first) = listing()? else { return Ok(false) };
        if !first.keys().map(PathBuf::as_path).eq(want.keys().copied()) {
            return Ok(false);
        }
        for (p, before) in &want {
            if !self.matches(p, before)? {
                return Ok(false);
            }
        }
        // 中身を読む間に変わっていないか、姿だけもう一度見る
        Ok(listing()? == Some(first))
    }

    /// ゴミ箱へ移す。移せなければ、元のままで失敗を返す
    pub fn trash(&mut self, note: &str, path: &Path, all: Vec<(PathBuf, Before)>) -> io::Result<Outcome> {
        let no = self.record(note, Step::Trash { path: path.into(), all: all.clone() })?;
        if !self.untouched(path, &all)? {
            return self.differs(no, None);
        }
        let full = match self.disk.full(path) {
            Ok(full) => full,
            Err(e) if moved_away(&e) => return self.differs(no, None),
            Err(e) => return Err(e),
        };
        match self.bin.put(&full) {
            Ok(at) => {
                self.flush(parent(path))?;
                Ok(Outcome::Done(Did { trashed: Some(at), ..Did::new(no, None) }))
            }
            Err(e) => {
                if self.disk.stat(path)?.is_some() {
                    self.finish(no)?;
                }
                Err(e)
            }
        }
    }

    /// オフのフォルダのファイルを、`old/` へ移す（消すのは、あとで [`Writer::sweep`]）。
    /// `forget` は、控えの行を消すもの。同じと確かめたあと、移す前に呼ぶ
    pub fn set_aside(&mut self, note: &str, path: &Path, before: Before, forget: impl FnOnce() -> io::Result<()>) -> io::Result<Outcome> {
        let name = random()?;
        let no = self.record(note, Step::SetAside { path: path.into(), before, name: name.clone() })?;
        // 中身を読み直せないものは、外さない
        if before.hash.is_none() || !self.matches(path, &before)? {
            return self.differs(no, None);
        }
        forget()?;
        match self.disk.set_aside(path, &own(Part::Old, &name)) {
            Ok(()) => {}
            Err(e) if moved_away(&e) => return self.differs(no, None),
            Err(e) => {
                if e.kind() == io::ErrorKind::Unsupported {
                    self.finish(no)?;
                }
                return Err(e);
            }
        }
        self.flush(parent(path))?;
        self.disk.sync(&Path::new(OWN).join("old"))?;
        match self.aside(no, path, &before, &name)? {
            Next::Done(did) => Ok(Outcome::Done(did)),
            Next::Redecide(left) | Next::Restored(left) => self.differs(no, left),
        }
    }

    /// `old/` に移ったものを見る。なければ決め直す
    fn aside(&mut self, no: u64, path: &Path, before: &Before, name: &str) -> io::Result<Next> {
        let spare = own(Part::Old, name);
        let Some((sort, _)) = self.disk.stat(&spare)? else { return Ok(Next::Redecide(None)) };
        // 直前に本人がフォルダやリンクに替えた。戻せなければ、呼ぶ側に返す
        if sort != Sort::File {
            return Ok(Next::Redecide(self.put_back(path, name)?));
        }
        let Some(old) = self.kept(name)? else { return Ok(Next::Redecide(None)) };
        let changed = old.stat.ino != before.stat.ino || old.hash != before.hash;
        Ok(Next::Done(Did { changed, old: Some(old), ..Did::new(no, None) }))
    }

    /// `old/` に移してしまった本人のものを、元の場所へ。戻せなければ、`old/` の姿を返す
    fn put_back(&mut self, path: &Path, name: &str) -> io::Result<Option<Old>> {
        match self.disk.place(&own(Part::Old, name), path) {
            Ok(_) => {
                self.flush(parent(path))?;
                Ok(None)
            }
            Err(e) if moved_away(&e) => self.kept(name),
            Err(e) => Err(e),
        }
    }

    /// 外すフォルダを消す。中に残ってよいのは、送らない名前のふつうのファイルだけで、それは一緒に消す。
    /// ほかのものが1つでもあれば、何も触らない。`forget` は、控えの行を消すもの。消す前に呼ぶ
    pub fn remove_folder(&mut self, note: &str, path: &Path, ino: u64, forget: impl FnOnce() -> io::Result<()>) -> io::Result<Removal> {
        if !self.look(path)?.is_some_and(|(sort, s)| sort == Sort::Dir && s.ino == ino) {
            return Ok(Removal::Differs);
        }
        let Some(names) = self.disk.list(path)? else { return Ok(Removal::Differs) };
        let mut junk = Vec::new();
        for name in names {
            let inside = path.join(&name);
            if !name.to_str().is_some_and(ignored) || !self.look(&inside)?.is_some_and(|(sort, _)| sort == Sort::File) {
                return Ok(Removal::Differs);
            }
            junk.push(inside);
        }
        forget()?;
        for inside in junk {
            if let Some(kept) = self.throw_away(note, &inside)? {
                return Ok(Removal::Kept(kept, inside));
            }
        }
        match self.disk.remove_empty_dir(path) {
            Ok(()) => {
                self.flush(parent(path))?;
                Ok(Removal::Removed)
            }
            // 途中で新しいものができた
            Err(e) if moved_away(&e) => Ok(Removal::Differs),
            Err(e) => Err(e),
        }
    }

    /// 送らない名前のファイルを1つ消す。`.eisdrive/` の外は消せないので、`old/` へ移してから
    fn throw_away(&mut self, note: &str, path: &Path) -> io::Result<Option<Kept>> {
        let name = random()?;
        let no = self.record(note, Step::Junk { path: path.into(), name: name.clone() })?;
        match self.disk.set_aside(path, &own(Part::Old, &name)) {
            Ok(()) => {}
            // もうない。残っていれば、フォルダは空にならず、消せない
            Err(e) if moved_away(&e) => return self.finish(no).map(|()| None),
            Err(e) => return Err(e),
        }
        let left = self.discard_junk(path, &name)?;
        if left.is_none() {
            self.finish(no)?;
        }
        Ok(left.map(|old| Kept { no, old }))
    }

    /// `old/` に移した、送らない名前のファイルを消す。ファイルでなければ（直前に替えた）、戻す
    fn discard_junk(&mut self, path: &Path, name: &str) -> io::Result<Option<Old>> {
        match self.disk.stat(&own(Part::Old, name))? {
            Some((Sort::File, _)) => self.disk.discard(Part::Old, name).map(|()| None),
            Some(_) => self.put_back(path, name),
            None => Ok(None),
        }
    }

    /// `old/` のものを片づける。`server` は、呼ぶ側が「この中身はサーバーにある」と言うもの。
    /// `since` は、`old` を受け取った時刻。10分たち、中身も ctime も受け取ったときのままなら消す
    pub fn sweep(&mut self, old: &Old, server: Hash, since: i64, now: i64) -> io::Result<Swept> {
        let path = old.path();
        let Some((sort, stat)) = self.disk.stat(&path)? else { return Ok(Swept::Gone) };
        if old.hash != Some(server) || sort != Sort::File || stat != old.stat {
            return Ok(Swept::Kept);
        }
        if now - since < KEEP_OLD {
            return Ok(Swept::Wait);
        }
        if self.content(&path)? != Some((server, old.stat)) {
            return Ok(Swept::Kept);
        }
        self.disk.discard(Part::Old, &old.name)?;
        Ok(Swept::Removed)
    }

    /// 開き直したときに、いちばん先に呼ぶ。残った記録ごとに、続けるか、戻すか、決め直すかを返す。
    /// 1つでエラーになっても、残りに進む。記録にも、エラーになった記録にも使わない `new/` のものは消す。
    /// `old/` のものは、記録になくても消さない
    pub fn recover(&mut self) -> io::Result<Recovered> {
        let mut out = Recovered::default();
        for (no, record) in self.journal.open()? {
            match self.resume(no, &record) {
                Ok(next) => out.next.push((no, record, next)),
                Err(e) => out.failed.push((no, record, e)),
            }
        }
        let used: Vec<&str> = out
            .failed
            .iter()
            .filter_map(|(_, record, _)| match &record.step {
                Step::Place { file, .. } | Step::Replace { file, .. } => Some(file.name.as_str()),
                _ => None,
            })
            .collect();
        // ここまで来た記録の書きかけは、置いたか、片づけたか、もう使わない
        out.cleanup = self.clean(&used).err();
        Ok(out)
    }

    /// `new/` のうち、`used` でないファイルを消す。1つで失敗しても、残りに進む
    fn clean(&self, used: &[&str]) -> io::Result<()> {
        let Some(names) = self.disk.list(&Path::new(OWN).join("new"))? else { return Ok(()) };
        let mut first = Ok(());
        for name in names.iter().filter_map(|n| n.to_str()).filter(|n| !used.contains(n)) {
            let done = self.disk.stat(&own(Part::New, name)).and_then(|found| match found {
                Some((Sort::File, _)) => self.disk.discard(Part::New, name),
                _ => Ok(()),
            });
            first = first.and(done);
        }
        first
    }

    fn resume(&mut self, no: u64, record: &Record) -> io::Result<Next> {
        Ok(match &record.step {
            Step::Place { file, to } => self.recover_place(no, file, to)?,
            Step::Replace { file, to, before } => self.recover_replace(no, file, to, before)?,
            Step::Move { from, to, before } => self.recover_move(no, from, to, before)?,
            Step::Swap { from, to, before, other, .. } => self.recover_swap(no, from, to, before, other)?,
            // 変わっていたかは、次の見直しで分かる。勝手には変え直さない
            Step::Mode { .. } => Next::Redecide(None),
            Step::Restore { name, ino, hash, to } => self.recover_restore(no, name, *ino, *hash, to)?,
            // 元の場所にあれば、触らずに決め直す
            Step::SetAside { path, before, name } => self.aside(no, path, before, name)?,
            Step::Junk { path, name } => Next::Redecide(self.discard_junk(path, name)?),
            Step::MakeDir { to } => match self.disk.stat(to) {
                Ok(Some((Sort::Dir, stat))) => Next::Done(Did::new(no, Some(stat))),
                Ok(_) => Next::Redecide(None),
                Err(e) if moved_away(&e) => Next::Redecide(None),
                Err(e) => return Err(e),
            },
            // 残っていれば、勝手には移さない。見直して、もう一度決める
            Step::Trash { path, .. } => match self.disk.stat(path) {
                Ok(None) => Next::Done(Did::new(no, None)),
                Ok(Some(_)) => Next::Redecide(None),
                Err(e) if moved_away(&e) => Next::Redecide(None),
                Err(e) => return Err(e),
            },
        })
    }

    /// 入れ替えが済んだかは、番号で見る
    fn recover_swap(&mut self, no: u64, from: &Path, to: &Path, before: &Before, other: &Before) -> io::Result<Next> {
        let is = |path: &Path, of: &Before| Ok::<_, io::Error>(self.look(path)?.is_some_and(|(_, s)| s.ino == of.stat.ino));
        // 片方を、そのあと本人が替えていても、もう片方が移っていれば、入れ替えは済んでいる
        if is(to, before)? || is(from, other)? {
            return Ok(Next::Done(self.traded(no, from, to, before, other)?));
        }
        Ok(self.trade(no, from, to, before, other)?.map_or(Next::Redecide(None), Next::Done))
    }

    fn recover_restore(&mut self, no: u64, name: &str, ino: u64, hash: Option<Hash>, to: &Path) -> io::Result<Next> {
        if self.look(to)?.is_some_and(|(_, s)| s.ino == ino) {
            return Ok(Next::Done(self.brought(no, ino, hash, to)?));
        }
        Ok(match self.bring_back(no, name, ino, hash, to)? {
            Some(did) => Next::Done(did),
            None => Next::Redecide(self.kept(name)?),
        })
    }

    /// 行き先の道を見る。途中がリンクなどに替わっていれば、ないことにする
    fn look(&self, path: &Path) -> io::Result<Option<(Sort, Stat)>> {
        match self.disk.stat(path) {
            Err(e) if moved_away(&e) => Ok(None),
            found => found,
        }
    }

    /// フォルダの一覧に、この字のままの名前がある。一覧を取れなければ、あることにする
    fn listed(&self, path: &Path) -> io::Result<bool> {
        let Some(name) = path.file_name() else { return Ok(true) };
        match self.disk.list(parent(path)) {
            Ok(names) => Ok(names.is_none_or(|names| names.iter().any(|n| n == name))),
            Err(e) if moved_away(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// 書き終えたままの、自分のファイルがそこにあるか
    fn ready(&self, path: &Path, file: &Staged) -> io::Result<bool> {
        Ok(self.disk.stat(path)?.is_some_and(|(sort, s)| sort == Sort::File && s.ino == file.stat.ino)
            && self.content(path)?.is_some_and(|(hash, _)| hash == file.hash))
    }

    /// 行き先にある、書いたはずのものの、いまの姿と、書いたものと違うか。中身も読む
    fn written(&self, to: &Path, file: &Staged) -> io::Result<(Option<Stat>, bool)> {
        self.settled(to, &Before { stat: file.stat, hash: Some(file.hash) })
    }

    /// 開き直して、置いたものが行き先にあった
    fn found(&self, no: u64, to: &Path, file: &Staged) -> io::Result<Did> {
        let (stat, changed) = self.written(to, file)?;
        Ok(Did { changed, ..Did::new(no, stat) })
    }

    fn recover_place(&mut self, no: u64, file: &Staged, to: &Path) -> io::Result<Next> {
        if self.look(to)?.is_some_and(|(_, s)| s.ino == file.stat.ino) {
            return Ok(Next::Done(self.found(no, to, file)?));
        }
        if !self.ready(&own(Part::New, &file.name), file)? {
            return Ok(Next::Redecide(None));
        }
        Ok(self.put_new(no, file, to)?.map_or(Next::Redecide(None), Next::Done))
    }

    fn recover_replace(&mut self, no: u64, file: &Staged, to: &Path, before: &Before) -> io::Result<Next> {
        let (fresh, spare) = (own(Part::New, &file.name), own(Part::Old, &file.name));
        let placed = self.look(to)?.filter(|(_, s)| s.ino == file.stat.ino);
        match self.disk.stat(&spare)? {
            // まだ入れ替えていないか、戻した
            Some((_, s)) if s.ino == file.stat.ino => {
                if !self.ready(&spare, file)? {
                    // その場で直された
                    return Ok(Next::Redecide(self.kept(&file.name)?));
                }
            }
            Some((sort, s)) => {
                // 入れ替え済みと言えるのは、行き先に書いたものがあるか、`old/` にあるのが前のものだと分かるときだけ
                let previous = s.ino == before.stat.ino
                    || sort == Sort::File && self.content(&spare)?.is_some_and(|(hash, _)| Some(hash) == before.hash);
                if placed.is_none() && !previous {
                    return Ok(Next::Redecide(self.kept(&file.name)?));
                }
                return Ok(self.after_swap(no, file, to, before, true)?.map_or_else(Next::Restored, Next::Done));
            }
            None => {
                if !self.ready(&fresh, file)? {
                    return Ok(match placed {
                        Some(_) => Next::Done(self.found(no, to, file)?),
                        None => Next::Redecide(None),
                    });
                }
            }
        }
        Ok(self.exchange(no, file, to, before)?.map_or_else(Next::Redecide, Next::Done))
    }

    fn recover_move(&mut self, no: u64, from: &Path, to: &Path, before: &Before) -> io::Result<Next> {
        let at_from = self.look(from)?;
        let at_to = self.look(to)?;
        // 大文字小文字を区別しないディスクでは、大文字小文字だけ変えたあと、元の名前でも同じものに届く。
        // 一覧に出る名前がなければ、元の場所にはない
        let left = at_from.is_some_and(|(_, s)| s.ino == before.stat.ino) && self.listed(from)?;
        if at_to.is_some_and(|(_, s)| s.ino == before.stat.ino) && !left {
            return Ok(Next::Done(self.arrived(no, from, to, before)?));
        }
        Ok(self.shift(no, from, to, before)?.map_or(Next::Redecide(None), Next::Done))
    }
}

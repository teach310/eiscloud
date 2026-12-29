//! フォルダに書く手順。1つの動きごとに、
//!
//! 1. 「これからすること」を記録に書く
//! 2. 直前に、あるはずのものと同じかを見る。違えば、触らずに [`Outcome::Differs`]
//! 3. 動かす
//! 4. 呼ぶ側が控えを進めてから、記録を消す（[`Writer::finish`]）
//!
//! 途中で落ちたら、次に開いたときに [`Writer::recover`] が、残った記録を見て続きを決める。
//!
//! 何も消さない：`.eisdrive/` の外から出る道は、ゴミ箱だけ。`new/` にあるのは、いつも自分で書いたものだけで、
//! 本人のものが出てくるかもしれない入れ替えは `old/` でする。

use crate::local::own;
use eisdrive::Hash;
use eisdrive::plan::Before;
use eisdrive::ports::{Bin, Disk, Part};
use eisdrive::state::{Sort, Stat};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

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
    MakeDir {
        to: PathBuf,
    },
    /// `all` は、`path` と、その中の全部
    Trash {
        path: PathBuf,
        all: Vec<(PathBuf, Before)>,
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
    /// 置いた、動かした、作ったものの、いまの姿
    pub stat: Option<Stat>,
    /// 動いたものか、出てきた古いものが、あるはずのものと違った。本人の直しとして残す
    pub changed: bool,
    pub old: Option<Old>,
    /// ゴミ箱の中の場所
    pub trashed: Option<PathBuf>,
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

pub struct Writer<'a, D: Disk, J: Journal, B: Bin> {
    pub disk: &'a D,
    pub journal: &'a mut J,
    pub bin: &'a B,
}

/// 替えた結果。しなかったときは、`old/` に残ったもの
type Swapped = Result<Did, Option<Old>>;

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
        let written = self.disk.create(&path, from, mtime, exec);
        match written {
            Ok((hash, stat)) if hash == want => Ok(Staged { name, hash, stat, exec }),
            Ok(_) => {
                self.disk.discard(Part::New, &name)?;
                Err(io::Error::new(io::ErrorKind::InvalidData, "受け取った中身が違う"))
            }
            Err(e) => {
                // 名前は使い回さないので、残っていれば自分の書きかけ
                let _ = self.disk.discard(Part::New, &name);
                Err(e)
            }
        }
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
                Ok(Some(Did { no, stat: Some(stat), changed: false, old: None, trashed: None }))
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
            Ok(true) => self.after_swap(no, file, to, before),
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

    /// 入れ替えたあと。出てきた古いほうを見る。リンクやフォルダなら、入れ替え直す
    fn after_swap(&mut self, no: u64, file: &Staged, to: &Path, before: &Before) -> io::Result<Swapped> {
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
        Ok(Ok(Did { no, stat: placed, changed, old: Some(old), trashed: None }))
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
        // 動かしたあとに本人が消したら、姿はない。動かしたことは伝える（次の見直しで、消したと分かる）
        let Some((sort, stat)) = self.look(to)? else { return Ok(Did { no, stat: None, changed: false, old: None, trashed: None }) };
        let changed = match (sort, before.hash) {
            (Sort::Dir, None) => stat.ino != before.stat.ino,
            (Sort::File, Some(want)) => !same_but_ctime(stat, before.stat) || self.content(to)?.is_none_or(|(got, _)| got != want),
            (_, Some(_)) => true,
            (_, None) => !same_but_ctime(stat, before.stat),
        };
        Ok(Did { no, stat: Some(stat), changed, old: None, trashed: None })
    }

    pub fn make_dir(&mut self, note: &str, to: &Path) -> io::Result<Outcome> {
        let no = self.record(note, Step::MakeDir { to: to.into() })?;
        match self.disk.make_dir(to) {
            Ok(stat) => Ok(Outcome::Done(Did { no, stat: Some(stat), changed: false, old: None, trashed: None })),
            Err(e) if moved_away(&e) => self.differs(no, None),
            Err(e) => Err(e),
        }
    }

    /// いま `path` の中にある全部。読めない所があれば false
    fn collect(&self, path: &Path, out: &mut BTreeMap<PathBuf, (Sort, Stat)>) -> io::Result<bool> {
        let Some(found) = self.disk.stat(path)? else { return Ok(false) };
        out.insert(path.into(), found);
        if found.0 != Sort::Dir {
            return Ok(true);
        }
        let Some(names) = self.disk.list(path)? else { return Ok(false) };
        for name in names {
            if !self.collect(&path.join(name), out)? {
                return Ok(false);
            }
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
                Ok(Outcome::Done(Did { no, stat: None, changed: false, old: None, trashed: Some(at) }))
            }
            Err(e) => {
                if self.disk.stat(path)?.is_some() {
                    self.finish(no)?;
                }
                Err(e)
            }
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
    /// 記録にない `new/` のものは消す。`old/` のものは、記録になくても消さない
    pub fn recover(&mut self) -> io::Result<Vec<(u64, Record, Next)>> {
        let mut out = Vec::new();
        for (no, record) in self.journal.open()? {
            let next = match &record.step {
                Step::Place { file, to } => self.recover_place(no, file, to)?,
                Step::Replace { file, to, before } => self.recover_replace(no, file, to, before)?,
                Step::Move { from, to, before } => self.recover_move(no, from, to, before)?,
                Step::MakeDir { to } => match self.disk.stat(to) {
                    Ok(Some((Sort::Dir, stat))) => Next::Done(Did { no, stat: Some(stat), changed: false, old: None, trashed: None }),
                    Ok(_) => Next::Redecide(None),
                    Err(e) if moved_away(&e) => Next::Redecide(None),
                    Err(e) => return Err(e),
                },
                // 残っていれば、勝手には移さない。見直して、もう一度決める
                Step::Trash { path, .. } => match self.disk.stat(path) {
                    Ok(None) => Next::Done(Did { no, stat: None, changed: false, old: None, trashed: None }),
                    Ok(Some(_)) => Next::Redecide(None),
                    Err(e) if moved_away(&e) => Next::Redecide(None),
                    Err(e) => return Err(e),
                },
            };
            out.push((no, record, next));
        }
        // ここまで来た記録の書きかけは、置いたか、片づけたか、もう使わない
        if let Some(names) = self.disk.list(&Path::new(crate::local::OWN).join("new"))? {
            for name in names.iter().filter_map(|n| n.to_str()) {
                if self.disk.stat(&own(Part::New, name))?.is_some_and(|(sort, _)| sort == Sort::File) {
                    self.disk.discard(Part::New, name)?;
                }
            }
        }
        Ok(out)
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

    fn recover_place(&mut self, no: u64, file: &Staged, to: &Path) -> io::Result<Next> {
        if let Some((_, stat)) = self.look(to)?.filter(|(_, s)| s.ino == file.stat.ino) {
            return Ok(Next::Done(Did { no, stat: Some(stat), changed: false, old: None, trashed: None }));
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
                return Ok(self.after_swap(no, file, to, before)?.map_or_else(Next::Restored, Next::Done));
            }
            None => {
                if !self.ready(&fresh, file)? {
                    return Ok(match placed {
                        Some((_, stat)) => Next::Done(Did { no, stat: Some(stat), changed: false, old: None, trashed: None }),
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

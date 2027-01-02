//! 見直しで決めたこと（[`Act`]）を、順にする。順と条件は、`drive/tests/world` の `Device::act` に合わせる。
//!
//! しなかったものは、何もせず、次の見直しに任せる。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash as _, Hasher};
use std::io;
use std::path::{Path, PathBuf};

use eisdrive::gate::Health;
use eisdrive::node::{self, Kind};
use eisdrive::plan::{Act, Before, Body, Plan};
use eisdrive::ports::{Ask, Bin, Disk};
use eisdrive::state::{Blob, Row, Scan, Server, Sort, Spot, Stat, There};
use eisdrive::{Hash, Id};
use eisdrive_disk::local::digest;
use eisdrive_disk::write::{Did, Moves, Outcome, Removal, Shift, Staged, Writer};
use eisdrive_store::{Change, Left, Records};

use crate::engine::{Engine, Fail, Halt, Note, Report, Retry, Stop, View, Why, halt};
use crate::{Fetched, Remote};

/// 同じ失敗を、次に試すまでの間（ミリ秒）
const FIRST_WAIT: i64 = 60_000;
const MOST_WAIT: i64 = 3_600_000;
const MOVE: u8 = 8;

/// 一覧の `entry` の道
pub(crate) fn entry_path(scan: &Scan, entry: usize) -> Option<PathBuf> {
    let mut names = Vec::new();
    let mut at = Some(entry);
    while let Some(e) = at {
        names.push(scan.get(e)?.name.as_deref()?);
        at = scan[e].up;
    }
    Some(names.iter().rev().collect())
}

pub(crate) fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new(""))
}

/// `a` が `b` に移った（`swapped` なら、`b` も `a` に）。中にあるものの道も変わる
fn moved(path: &mut PathBuf, a: &Path, b: &Path, swapped: bool) {
    let under = |from: &Path, to: &Path, path: &Path| {
        path.strip_prefix(from).ok().map(|rest| if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) })
    };
    if let Some(new) = under(a, b, path).or_else(|| swapped.then(|| under(b, a, path)).flatten()) {
        *path = new;
    }
}

/// この回の間の、ものの道。作った、動かしたフォルダの、いまの道を追う
struct Paths<'a> {
    scan: &'a Scan,
    item: &'a [Option<Id>],
    /// 一覧の順の、いまの道
    at: Vec<Option<PathBuf>>,
    /// 件 → 一覧の番号
    entry: HashMap<&'a Id, usize>,
    /// この回で作ったフォルダの、道と番号
    made: HashMap<Id, (PathBuf, u64)>,
}

impl<'a> Paths<'a> {
    fn new(scan: &'a Scan, plan: &'a Plan) -> Paths<'a> {
        let at = (0..scan.len()).map(|e| entry_path(scan, e)).collect();
        let entry = plan.item.iter().enumerate().filter_map(|(e, id)| Some((id.as_ref()?, e))).collect();
        Paths { scan, item: &plan.item, at, entry, made: HashMap::new() }
    }
    fn of(&self, entry: usize) -> io::Result<PathBuf> {
        self.at.get(entry).cloned().flatten().ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
    /// 件 `id` のフォルダ（None はいちばん上）の、道と番号
    fn dir(&self, id: Option<&Id>) -> Option<(PathBuf, Option<u64>)> {
        let Some(id) = id else { return Some((PathBuf::new(), None)) };
        if let Some((path, ino)) = self.made.get(id) {
            return Some((path.clone(), Some(*ino)));
        }
        let &e = self.entry.get(id)?;
        let entry = self.scan.get(e).filter(|x| x.sort == Sort::Dir)?;
        Some((self.at[e].clone()?, Some(entry.stat.ino)))
    }
    /// 道にあるフォルダの件。いちばん上は Some(None)。分からなければ None
    fn id_of(&self, path: &Path) -> Option<Option<Id>> {
        if path.as_os_str().is_empty() {
            return Some(None);
        }
        if let Some((id, _)) = self.made.iter().find(|(_, (p, _))| p == path) {
            return Some(Some(id.clone()));
        }
        let e = self.at.iter().position(|p| p.as_deref() == Some(path))?;
        self.item.get(e)?.clone().map(Some)
    }
    fn moved(&mut self, a: &Path, b: &Path, swapped: bool) {
        for path in self.at.iter_mut().flatten().chain(self.made.values_mut().map(|m| &mut m.0)) {
            moved(path, a, b, swapped);
        }
    }
}

/// フォルダの姿の印。変わったら、失敗したものもすぐ試す
fn sign(scan: &Scan) -> u64 {
    let mut hasher = DefaultHasher::new();
    for e in scan {
        (e.up, &e.name, e.stat.ino, e.stat.size, e.stat.mtime, e.stat.ctime).hash(&mut hasher);
    }
    hasher.finish()
}

/// 失敗を覚える名前と、動きの種類
fn key(paths: &Paths, act: &Act) -> (String, u8) {
    let at = |e: &usize| paths.of(*e).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    match act {
        Act::Read { entry } => (at(entry), 0),
        Act::Put { id, .. } => (id.clone(), 1),
        Act::Delete { id, .. } => (id.clone(), 2),
        Act::Agree { id, .. } => (id.clone(), 3),
        Act::Make { id, .. } => (id.clone(), 4),
        Act::Replace { id, .. } => (id.clone(), 5),
        Act::Mode { id, .. } => (id.clone(), 6),
        Act::Aside { entry, .. } => (at(entry), 7),
        Act::Move { id, .. } => (id.clone(), MOVE),
        Act::Trash { id, .. } => (id.clone(), 9),
        Act::Know { id, .. } => (id.clone(), 10),
        Act::Forget { id } => (id.clone(), 11),
        Act::Remove { id, .. } => (id.clone(), 12),
    }
}

/// 置いた、動かしたあとの控えの姿。本人が直したと分かれば `known`（書いた、元の姿）のままにして、次の見直しで読ませる。
/// 見た時刻が、置いたものの ctime より前だと、直後の直しを見落とすので、後ろのほうを使う
fn settled(row: &mut Row, stat: Option<Stat>, changed: bool, known: Stat, now: i64) {
    row.spot.stat = stat.filter(|_| !changed).unwrap_or(known);
    row.spot.seen = now.max(row.spot.stat.ctime);
}

impl<D: Disk, B: Bin, R: Remote, A: Ask> Engine<D, B, R, A> {
    /// このフォルダの、書く手順
    pub(crate) fn with_writer<T>(&self, i: usize, f: impl FnOnce(&mut Writer<D, Records, B>) -> T) -> T {
        let folder = &self.folders[i];
        let mut journal = self.store.space(folder.area).journal();
        f(&mut Writer { disk: &folder.disk, journal: &mut journal, bin: &self.bin })
    }

    pub(crate) fn apply(&self, i: usize, change: &Change) -> Result<(), Fail> {
        Ok(self.store.space(self.folders[i].area).apply(change)?)
    }

    /// 読んで、ハッシュを覚える。`want` の姿のままのときだけ
    fn read(&mut self, i: usize, path: &Path, want: Stat) -> io::Result<bool> {
        let folder = &mut self.folders[i];
        if let Some((hash, stat)) = folder.disk.hash(path)?
            && stat == want
        {
            folder.hashes.insert(stat.ino, (stat, hash));
            return Ok(true);
        }
        Ok(false)
    }

    /// 中身が違ってしなかったとき、読んだハッシュを次の一覧に入れる（時刻が変わらない書き込みがある）
    fn reread(&mut self, i: usize, path: &Path, before: &Before) -> io::Result<()> {
        if before.hash.is_some() && self.folders[i].disk.stat(path)?.is_some_and(|(_, s)| s == before.stat) {
            self.read(i, path, before.stat)?;
        }
        Ok(())
    }

    /// `false` は、間を空けて待っている
    fn due(&self, i: usize, key: &(String, u8), sign: u64, now: i64) -> bool {
        self.folders[i].retries.get(key).is_none_or(|r| now >= r.at || r.sign != sign)
    }

    /// 失敗を覚えて、知らせる。この回を続けられなければ `Err`
    #[allow(clippy::too_many_arguments)]
    fn failed(
        &mut self,
        i: usize,
        key: (String, u8),
        path: String,
        kind: io::ErrorKind,
        sign: u64,
        now: i64,
        report: &mut Report,
    ) -> Result<(), Halt> {
        // フォルダが見つからなくなったのなら、止める
        if !matches!(self.health(i)?, Health::Good) {
            return Err(Halt::Folder(Stop::Failed(kind)));
        }
        let folder = &mut self.folders[i];
        let wait = folder.retries.get(&key).map_or(FIRST_WAIT, |r| (r.wait * 2).min(MOST_WAIT));
        folder.retries.insert(key, Retry { at: now + wait, wait, sign });
        report.notes.push(Note { area: folder.area, path, why: Why::Failed(kind) });
        Ok(())
    }

    pub(crate) fn carry_out(
        &mut self,
        i: usize,
        now: i64,
        view: &View,
        plan: &Plan,
        server: &Server,
        report: &mut Report,
    ) -> Result<(), Halt> {
        if plan.acts.is_empty() {
            return Ok(());
        }
        self.advance(i)?;
        let sign = sign(&view.scan);
        let mut paths = Paths::new(&view.scan, plan);
        self.moves(i, now, view, plan, &mut paths, sign, report)?;
        // 前の動きができなかったら、それを前提にする後ろの動きもしない
        let up = |id: &Id| server.get(id).and_then(There::as_live).and_then(|l| l.node.parent.clone());
        // 書けなかった件は、控えの行を忘れない
        let mut unsent: HashSet<&Id> = HashSet::new();
        // 中のものを消せなかった（外せなかった）フォルダは、上まで消さない（中から先に消す順に並んでいる）
        let mut stays: HashSet<Id> = HashSet::new();
        for act in plan.acts.iter().filter(|a| !matches!(a, Act::Move { .. })) {
            match act {
                Act::Forget { id } if unsent.contains(id) => continue,
                Act::Delete { id, .. } | Act::Remove { id, .. } if stays.contains(id) => {
                    stays.extend(up(id));
                    continue;
                }
                _ => {}
            }
            let key = key(&paths, act);
            if !self.due(i, &key, sign, now) {
                report.waiting = true;
                match act {
                    Act::Put { id, .. } => drop(unsent.insert(id)),
                    Act::Delete { id, .. } | Act::Remove { id, .. } => stays.extend(up(id)),
                    _ => {}
                }
                continue;
            }
            let shown = match act {
                Act::Make { row, .. } => paths.dir(row.spot.parent.as_ref()).map(|d| d.0.join(&row.spot.name)),
                Act::Read { entry }
                | Act::Replace { entry, .. }
                | Act::Mode { entry, .. }
                | Act::Aside { entry, .. }
                | Act::Trash { entry, .. } => paths.of(*entry).ok(),
                Act::Put { id, .. } => paths.entry.get(id).and_then(|&e| paths.of(e).ok()),
                Act::Remove { entry, .. } => paths.of(*entry).ok(),
                _ => None,
            };
            match self.one(i, now, view, server, act, &mut paths) {
                Ok(done) => {
                    if let Act::Delete { id, .. } | Act::Remove { id, .. } = act
                        && !done
                    {
                        stays.extend(up(id));
                    }
                    report.done += usize::from(done);
                    // 前提が変わった、受け取っている途中、などで、しなかった。次の見直しで決め直す
                    report.waiting |= !done;
                    self.folders[i].retries.remove(&key);
                }
                Err(Fail::Halt(halt)) => return Err(halt),
                Err(Fail::One(kind)) => {
                    match act {
                        Act::Put { id, .. } => drop(unsent.insert(id)),
                        Act::Delete { id, .. } | Act::Remove { id, .. } => stays.extend(up(id)),
                        _ => {}
                    }
                    // 途中まで進んだ記録が残っていれば、次の見直しの前に片づける
                    self.folders[i].recovered = false;
                    let shown = shown.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                    self.failed(i, key, shown, kind, sign, now, report)?;
                }
            }
        }
        Ok(())
    }

    /// 1つする。`false` は、しなかった
    fn one(&mut self, i: usize, now: i64, view: &View, server: &Server, act: &Act, paths: &mut Paths) -> Result<bool, Fail> {
        let area = self.folders[i].area;
        match act {
            Act::Read { entry } => Ok(self.read(i, &paths.of(*entry)?, view.scan[*entry].stat)?),
            Act::Put { id, node, body, ver, row } => {
                if self.remote.version(area, id)? != *ver {
                    return Ok(false);
                }
                let mut row = row.as_deref().cloned();
                let file = match body {
                    Body::Send(entry) => {
                        let Some(blob) = row.as_mut().and_then(|r| r.blob.as_mut()) else { return Ok(false) };
                        let Some(file) = self.send(i, &paths.of(*entry)?, view.scan[*entry].stat, blob.hash)? else {
                            return Ok(false);
                        };
                        blob.file = file;
                        // 大きさは、送る写しで確かめた一覧のもの
                        Some(Blob { size: view.scan[*entry].stat.size, ..blob.clone() })
                    }
                    Body::Reuse(file) => {
                        let Some(blob) = row.as_ref().and_then(|r| r.blob.as_ref()) else { return Ok(false) };
                        Some(Blob { file: file.clone(), ..blob.clone() })
                    }
                    Body::Keep => match server.get(id) {
                        Some(There::Live(live)) => live.blob.clone(),
                        _ => None,
                    },
                };
                // 中身のないファイルは、書かない
                if file.is_some() != (node.kind == Kind::File) {
                    return Ok(false);
                }
                if let Some(row) = row {
                    self.apply(i, &Change { put: &[(id.clone(), row)], ..Change::default() })?;
                }
                Ok(self.remote.put(area, id, &node::write(node), file.as_ref(), ver.as_deref())?)
            }
            Act::Agree { id, data } => Ok(self.remote.put(area, id, data, None, None)?),
            Act::Delete { id, ver, mark } => {
                if self.remote.version(area, id)?.as_ref() != Some(ver) {
                    return Ok(false);
                }
                self.still_there(i)?;
                if !self.remote.delete(area, id, ver, mark)? {
                    return Ok(false);
                }
                self.apply(i, &Change { remove: std::slice::from_ref(id), ..Change::default() })?;
                Ok(true)
            }
            Act::Make { id, row } => self.make(i, now, id, row, paths),
            Act::Replace { id, entry, old, row } => self.replace(i, now, id, &paths.of(*entry)?, *old, row),
            Act::Mode { id, entry, row } => {
                let path = paths.of(*entry)?;
                let hash = view.scan[*entry].hash.or_else(|| row.blob.as_ref().map(|b| b.hash));
                let before = Before { stat: view.scan[*entry].stat, hash };
                match self.with_writer(i, |w| w.set_mode(id, &path, row.node.exec, before))? {
                    Outcome::Done(did) => {
                        let mut row = (**row).clone();
                        settled(&mut row, did.stat, did.changed, before.stat, now);
                        self.apply(i, &Change { put: &[(id.clone(), row)], done: &[did.no], ..Change::default() })?;
                        Ok(true)
                    }
                    Outcome::Differs(_) => {
                        self.reread(i, &path, &before)?;
                        Ok(false)
                    }
                }
            }
            Act::Aside { id, entry, name } => {
                let from = paths.of(*entry)?;
                let to = parent(&from).join(name);
                let e = &view.scan[*entry];
                let known = id.as_ref().and_then(|id| view.rows.get(id)).and_then(|r| r.blob.as_ref().map(|b| b.hash));
                let before = Before { stat: e.stat, hash: e.hash.or(known).filter(|_| e.sort == Sort::File) };
                let disk = &self.folders[i].disk;
                if disk.stat(&from)?.is_none_or(|(_, s)| s != e.stat) || disk.stat(&to)?.is_some() {
                    return Ok(false);
                }
                // 行を先に消す。残ったまま落ちると、本人が名前を変えたように見える
                if let Some(id) = id {
                    self.apply(i, &Change { remove: std::slice::from_ref(id), ..Change::default() })?;
                }
                let note = id.clone().unwrap_or_default();
                match self.with_writer(i, |w| w.rename(&note, &from, &to, before))? {
                    Outcome::Done(did) => {
                        paths.moved(&from, &to, false);
                        self.apply(i, &Change { done: &[did.no], ..Change::default() })?;
                        Ok(true)
                    }
                    Outcome::Differs(_) => {
                        self.reread(i, &from, &before)?;
                        Ok(false)
                    }
                }
            }
            Act::Trash { id, entry, old, all } => {
                self.still_there(i)?;
                let path = paths.of(*entry)?;
                let list = old.iter().map(|&(e, before)| Ok((paths.of(e)?, before))).collect::<io::Result<Vec<_>>>()?;
                match self.with_writer(i, |w| w.trash(id, &path, list.clone())) {
                    Ok(Outcome::Done(did)) => {
                        self.apply(i, &Change { remove: all, done: &[did.no], ..Change::default() })?;
                        Ok(true)
                    }
                    Ok(Outcome::Differs(_)) => {
                        for (path, before) in &list {
                            self.reread(i, path, before)?;
                        }
                        Ok(false)
                    }
                    // 元の道がもうなければ、消えたものとして、次の見直しに任せる
                    Err(_) if matches!(self.folders[i].disk.stat(&path), Ok(None)) => {
                        self.folders[i].recovered = false;
                        Ok(false)
                    }
                    Err(e) => Err(e.into()),
                }
            }
            Act::Know { id, row } => {
                self.apply(i, &Change { put: &[(id.clone(), (**row).clone())], ..Change::default() })?;
                Ok(true)
            }
            Act::Forget { id } => {
                self.apply(i, &Change { remove: std::slice::from_ref(id), ..Change::default() })?;
                Ok(true)
            }
            Act::Remove { id, entry, old } => {
                // 決めたときの版のままでなければ、外さない
                let ver = server.get(id).and_then(There::as_live).map(|l| &l.ver);
                if ver.is_none() || self.remote.version(area, id)?.as_ref() != ver {
                    return Ok(false);
                }
                self.still_there(i)?;
                let path = paths.of(*entry)?;
                match view.scan[*entry].sort {
                    Sort::Dir => self.remove_folder(i, now, id, &path, old.stat.ino),
                    _ => self.set_aside(i, now, id, &path, old),
                }
            }
            // 名前の変更は、`moves` でまとめてする
            Act::Move { .. } => Ok(false),
        }
    }

    /// オフのファイルを外す。控えの行を消してから、`old/` へ移す（片づけは `tidy_old`）
    fn set_aside(&mut self, i: usize, now: i64, id: &Id, path: &Path, before: &Before) -> Result<bool, Fail> {
        let space = self.store.space(self.folders[i].area);
        let forget = || space.apply(&Change { remove: std::slice::from_ref(id), ..Change::default() }).map_err(io::Error::other);
        let was = path.to_string_lossy().into_owned();
        match self.with_writer(i, |w| w.set_aside(id, path, *before, forget))? {
            Outcome::Done(did) => {
                let old: Vec<Left> = did
                    .old
                    .into_iter()
                    .map(|old| Left { restore: did.changed || old.hash.is_none(), old, id: Some(id.clone()), at: now, was: was.clone() })
                    .collect();
                self.apply(i, &Change { old: &old, done: &[did.no], ..Change::default() })?;
                Ok(true)
            }
            Outcome::Differs(Some(kept)) => {
                let old = [Left { old: kept.old, id: Some(id.clone()), at: now, was, restore: true }];
                self.apply(i, &Change { old: &old, done: &[kept.no], ..Change::default() })?;
                Ok(false)
            }
            Outcome::Differs(None) => {
                self.reread(i, path, before)?;
                Ok(false)
            }
        }
    }

    /// オフの、中身を外し終えたフォルダを消す
    fn remove_folder(&mut self, i: usize, now: i64, id: &Id, path: &Path, ino: u64) -> Result<bool, Fail> {
        let space = self.store.space(self.folders[i].area);
        let forget = || space.apply(&Change { remove: std::slice::from_ref(id), ..Change::default() }).map_err(io::Error::other);
        match self.with_writer(i, |w| w.remove_folder(id, path, ino, forget))? {
            Removal::Removed => Ok(true),
            Removal::Differs => Ok(false),
            Removal::Kept(kept, inside) => {
                let was = inside.to_string_lossy().into_owned();
                let old = [Left { old: kept.old, id: None, at: now, was, restore: true }];
                self.apply(i, &Change { old: &old, done: &[kept.no], ..Change::default() })?;
                Ok(false)
            }
        }
    }

    /// 消す直前に、もう一度フォルダを見る
    fn still_there(&mut self, i: usize) -> Result<(), Fail> {
        match self.health(i).map_err(Fail::Halt)? {
            Health::Good => Ok(()),
            Health::Rewound => Err(Fail::Halt(Halt::Folder(Stop::OtherTerminal))),
            Health::Missing => Err(Fail::Halt(Halt::Folder(Stop::Missing))),
            Health::Replaced => Err(Fail::Halt(Halt::Folder(Stop::Replaced))),
            Health::Empty => Err(Fail::Halt(Halt::Folder(Stop::Empty))),
        }
    }

    /// フォルダのファイルの写しを作って渡し、ファイルの ID をもらう。一覧のあとに変わっていたら None
    fn send(&mut self, i: usize, path: &Path, want: Stat, hash: Hash) -> Result<Option<String>, Fail> {
        let area = self.folders[i].area;
        let disk = &self.folders[i].disk;
        let unchanged = || Ok::<_, io::Error>(disk.stat(path)?.is_some_and(|(sort, s)| sort == Sort::File && s == want));
        if !unchanged()? {
            return Ok(None);
        }
        let mut from = disk.read(path)?;
        let copy = self.remote.spool(area)?;
        let copied = (|| {
            let mut to = fs::File::create_new(&copy)?;
            let got = digest(&mut from, Some(&mut to))?;
            to.sync_all()?;
            let size = to.metadata()?.len();
            Ok::<_, io::Error>((got, size, unchanged()?))
        })();
        let file = match copied {
            Ok((got, size, true)) if got == hash && size == want.size => self.remote.upload(area, &copy, got, size).map(Some),
            Ok((got, _, same)) => {
                // 読めたものが予定と違う。覚えておいて、次の見直しで決め直す
                if same && got != hash {
                    self.folders[i].hashes.insert(want.ino, (want, got));
                }
                Ok(None)
            }
            Err(e) => Err(e),
        };
        if !matches!(file, Ok(Some(_))) {
            // 渡していないので、まだ自分のもの。なくてもよい
            let _ = fs::remove_file(&copy);
        }
        Ok(file?)
    }

    /// サーバーの中身を `new/` に書く。取っている途中なら None
    fn stage(&mut self, i: usize, now: i64, id: &Id, row: &Row) -> Result<Option<(Staged, PathBuf)>, Fail> {
        let area = self.folders[i].area;
        let Some(blob) = &row.blob else { return Err(Fail::One(io::ErrorKind::InvalidData)) };
        let temp = match self.remote.fetch(area, id, blob)? {
            Fetched::Ready(temp) => temp,
            Fetched::Busy => return Ok(None),
            Fetched::Failed => return Err(Fail::One(io::ErrorKind::Other)),
        };
        let mtime = if row.node.mtime > 0 { row.node.mtime } else { now };
        let staged =
            fs::File::open(&temp).and_then(|mut from| self.with_writer(i, |w| w.stage(&mut from, blob.hash, mtime, row.node.exec)));
        match staged {
            Ok(staged) => Ok(Some((staged, temp))),
            Err(e) => {
                self.remote.release(area, &temp)?;
                Err(e.into())
            }
        }
    }

    fn make(&mut self, i: usize, now: i64, id: &Id, row: &Row, paths: &mut Paths) -> Result<bool, Fail> {
        let Some((dir, ino)) = paths.dir(row.spot.parent.as_ref()) else { return Ok(false) };
        // 入れるフォルダが、本人に別のものに替えられていたら、入れない
        if let Some(ino) = ino
            && self.folders[i].disk.stat(&dir)?.is_none_or(|(_, s)| s.ino != ino)
        {
            return Ok(false);
        }
        let to = dir.join(&row.spot.name);
        if self.folders[i].disk.stat(&to)?.is_some() {
            return Ok(false);
        }
        let mut row = row.clone();
        if row.node.kind == Kind::Dir {
            let Outcome::Done(Did { no, stat: Some(stat), .. }) = self.with_writer(i, |w| w.make_dir(id, &to))? else {
                return Ok(false);
            };
            settled(&mut row, Some(stat), false, stat, now);
            self.apply(i, &Change { put: &[(id.clone(), row)], done: &[no], ..Change::default() })?;
            paths.made.insert(id.clone(), (to, stat.ino));
            return Ok(true);
        }
        let Some((staged, temp)) = self.stage(i, now, id, &row)? else { return Ok(false) };
        let written = staged.stat;
        let placed = self.with_writer(i, |w| w.place(id, staged, &to));
        let done = match placed {
            Ok(Outcome::Done(did)) => {
                settled(&mut row, did.stat, did.changed, written, now);
                self.apply(i, &Change { put: &[(id.clone(), row)], done: &[did.no], ..Change::default() })?;
                true
            }
            Ok(Outcome::Differs(_)) => false,
            Err(e) => {
                self.remote.release(self.folders[i].area, &temp)?;
                return Err(e.into());
            }
        };
        self.remote.release(self.folders[i].area, &temp)?;
        Ok(done)
    }

    fn replace(&mut self, i: usize, now: i64, id: &Id, to: &Path, before: Before, row: &Row) -> Result<bool, Fail> {
        // 違っていると分かるものは、取りに行かない
        if self.folders[i].disk.stat(to)?.is_none_or(|(_, s)| s != before.stat) {
            return Ok(false);
        }
        let Some((staged, temp)) = self.stage(i, now, id, row)? else { return Ok(false) };
        let written = staged.stat;
        let replaced = self.with_writer(i, |w| w.replace(id, staged, to, before));
        let area = self.folders[i].area;
        let was = to.to_string_lossy().into_owned();
        let done = match replaced {
            Ok(Outcome::Done(did)) => {
                let mut row = row.clone();
                // `changed` は、出てきた古いものの話。置いたものが替わっていれば、`stat` がない
                settled(&mut row, did.stat, false, written, now);
                let old: Vec<Left> = did
                    .old
                    .into_iter()
                    .map(|old| Left { restore: did.changed || old.hash.is_none(), old, id: Some(id.clone()), at: now, was: was.clone() })
                    .collect();
                self.apply(i, &Change { put: &[(id.clone(), row)], old: &old, done: &[did.no], ..Change::default() })?;
                true
            }
            Ok(Outcome::Differs(kept)) => {
                match kept {
                    Some(kept) => {
                        let old = [Left { old: kept.old, id: Some(id.clone()), at: now, was, restore: true }];
                        self.apply(i, &Change { old: &old, done: &[kept.no], ..Change::default() })?;
                    }
                    None => self.reread(i, to, &before)?,
                }
                false
            }
            Err(e) => {
                self.remote.release(area, &temp)?;
                return Err(e.into());
            }
        };
        self.remote.release(area, &temp)?;
        Ok(done)
    }

    /// 名前の変更は、まとめて先にする
    #[allow(clippy::too_many_arguments)]
    fn moves(
        &mut self,
        i: usize,
        now: i64,
        view: &View,
        plan: &Plan,
        paths: &mut Paths,
        sign: u64,
        report: &mut Report,
    ) -> Result<(), Halt> {
        let wanted: HashMap<&Id, (usize, &Row)> = plan
            .acts
            .iter()
            .filter_map(|a| match a {
                Act::Move { id, entry, row } if self.due(i, &(id.clone(), MOVE), sign, now) => Some((id, (*entry, &**row))),
                _ => None,
            })
            .collect();
        report.waiting |= plan.acts.iter().filter(|a| matches!(a, Act::Move { .. })).count() > wanted.len();
        if wanted.is_empty() {
            return Ok(());
        }
        let mut list = Vec::new();
        let mut items = Vec::new();
        for act in &plan.acts {
            let Act::Move { id, .. } = act else { continue };
            let Some(&(entry, row)) = wanted.get(id) else { continue };
            let (Ok(from), Some(to)) = (paths.of(entry), destination(id, &wanted, paths, &mut HashSet::new())) else { continue };
            let e = &view.scan[entry];
            let known = view.rows.get(id).and_then(|r| r.blob.as_ref().map(|b| b.hash));
            let before = Before { stat: e.stat, hash: e.hash.or(known).filter(|_| e.sort == Sort::File) };
            list.push(Shift { note: id.clone(), from, to, before });
            items.push((id, entry, row));
        }
        // 行き先が分からず、動かさないものは、次の見直しに任せる
        report.waiting |= items.len() < wanted.len();
        let mut moves = Moves::new(list);
        loop {
            let was: Vec<PathBuf> = (0..items.len()).map(|n| moves.at(n).to_path_buf()).collect();
            let turn = match self.with_writer(i, |w| w.next_move(&mut moves)) {
                Ok(Some(turn)) => turn,
                Ok(None) => break,
                Err(e) => return self.move_failed(i, e, &items, paths, sign, now, report),
            };
            let Outcome::Done(did) = turn.outcome else {
                report.waiting = true;
                continue;
            };
            match turn.items[..] {
                [a] => paths.moved(&was[a], moves.at(a), false),
                [a, b] => paths.moved(&was[a], &was[b], true),
                _ => {}
            }
            let mut rows = Vec::new();
            for (at, &n) in turn.items.iter().enumerate() {
                let (id, entry, row) = items[n];
                let (stat, changed) = match (at, did.other) {
                    (0, _) | (_, None) => (did.stat, did.changed),
                    (_, Some(other)) => (other.stat, other.changed),
                };
                let path = moves.at(n);
                let Some(name) = path.file_name().and_then(|x| x.to_str()) else { continue };
                let Some(up) = paths.id_of(parent(path)) else { continue };
                // 行き先に着いていないものは、控えの場所だけを、いまある所に合わせる
                let mut next = if up == row.spot.parent && name == row.spot.name {
                    row.clone()
                } else {
                    let Some(old) = view.rows.get(id) else { continue };
                    let spot = Spot { parent: up, name: name.into(), ..old.spot.clone() };
                    Row { spot, ..old.clone() }
                };
                settled(&mut next, stat, changed, view.scan[entry].stat, now);
                rows.push((id.clone(), next));
                self.folders[i].retries.remove(&(id.clone(), MOVE));
            }
            report.done += 1;
            self.store.space(self.folders[i].area).apply(&Change { put: &rows, done: &[did.no], ..Change::default() })?;
        }
        let area = self.folders[i].area;
        for &n in moves.stuck() {
            report.notes.push(Note { area, path: moves.at(n).to_string_lossy().into_owned(), why: Why::Stuck });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn move_failed(
        &mut self,
        i: usize,
        error: io::Error,
        items: &[(&Id, usize, &Row)],
        paths: &Paths,
        sign: u64,
        now: i64,
        report: &mut Report,
    ) -> Result<(), Halt> {
        let kind = match Fail::from(error) {
            Fail::Halt(halt) => return Err(halt),
            Fail::One(kind) => kind,
        };
        self.folders[i].recovered = false;
        // 残った記録から、どれで失敗したかを見る。分からなければ、全部を待たせる
        let open: Vec<String> = {
            use eisdrive_disk::write::Journal;
            let journal = self.store.space(self.folders[i].area).journal();
            journal.open().map_err(halt)?.into_iter().map(|(_, r)| r.note).collect()
        };
        let mut failing: Vec<&(&Id, usize, &Row)> = items.iter().filter(|(id, ..)| open.contains(id)).collect();
        if failing.is_empty() {
            failing = items.iter().collect();
        }
        for &&(id, entry, _) in &failing {
            let path = paths.of(entry).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            self.failed(i, (id.clone(), MOVE), path, kind, sign, now, report)?;
        }
        Ok(())
    }
}

/// 全部を動かし終わったあとの道。一緒に動くフォルダの中なら、その新しい道から
fn destination(id: &Id, wanted: &HashMap<&Id, (usize, &Row)>, paths: &Paths, seen: &mut HashSet<Id>) -> Option<PathBuf> {
    let &(_, row) = wanted.get(id)?;
    if !seen.insert(id.clone()) {
        return None;
    }
    let dir = match &row.spot.parent {
        None => PathBuf::new(),
        Some(p) => current(p, wanted, paths, seen)?,
    };
    Some(dir.join(&row.spot.name))
}

/// フォルダ `id` の、全部を動かし終わったあとの道
fn current(id: &Id, wanted: &HashMap<&Id, (usize, &Row)>, paths: &Paths, seen: &mut HashSet<Id>) -> Option<PathBuf> {
    if wanted.contains_key(id) {
        return destination(id, wanted, paths, seen);
    }
    // `wanted` のものは destination が数える。ここで先に数えると、循環と取り違える
    if !seen.insert(id.clone()) {
        return None;
    }
    let &e = paths.entry.get(id)?;
    let entry = paths.scan.get(e).filter(|x| x.sort == Sort::Dir)?;
    let name = entry.name.as_ref()?;
    let dir = match entry.up {
        None => PathBuf::new(),
        Some(up) => {
            let up = paths.item.get(up)?.as_ref()?;
            current(up, wanted, paths, seen)?
        }
    };
    Some(dir.join(name))
}

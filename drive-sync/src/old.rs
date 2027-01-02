//! `.eisdrive/old/` に残ったものと、開き直したときの続き。
//!
//! `old/` のものは、2つに分ける。控えのとおりだった古い中身は、時間がたったら片づける（[`Writer::sweep`]）。
//! 本人のものかもしれないものは、「両方残す」と同じ付け方の名前で、フォルダに戻す。勝手には消さない。

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use eisdrive::Id;
use eisdrive::name::{conflict, key, normal};
use eisdrive::ports::{Bin, Disk, Part};
use eisdrive::state::Sort;
use eisdrive_disk::local::own;
use eisdrive_disk::write::{Journal, Next, Old, Outcome, Record, Step, Swept};
use eisdrive_store::{Change, Left};

use crate::Remote;
use crate::act::parent;
use crate::engine::{Engine, Fail, Halt, Note, Report, Stop, Why, halt};
use eisdrive::ports::Ask;

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl<D: Disk, B: Bin, R: Remote, A: Ask> Engine<D, B, R, A> {
    /// 残った記録の続きをする。書くのは `old/` の一覧と記録だけで、控えの行は進めない（次の見直しが、いまの姿から決める）。
    /// 直すのは2つだけ。ゴミ箱へ移し終えたものの行は消す（残すと、本人が消したと読んで、サーバーの件まで消す）。
    /// 同じフォルダの中で名前を変え終えたものは、行の名前を合わせる
    pub(crate) fn recover(&mut self, i: usize, now: i64) -> Result<(), Halt> {
        let recovered = self.with_writer(i, |w| w.recover()).map_err(halt)?;
        let (mut old, mut done, mut forget) = (Vec::new(), Vec::new(), Vec::new());
        let mut trashed: Vec<Id> = Vec::new();
        // 同じフォルダの中で、名前だけを変え終えたもの
        let mut renamed: Vec<(Id, String)> = Vec::new();
        for (no, record, next) in recovered.next {
            done.push(no);
            let id = Some(record.note.clone()).filter(|n| !n.is_empty());
            let mut keep = |found: Old, restore: bool, was: &Path| {
                let restore = restore || found.hash.is_none();
                old.push(Left { old: found, id: id.clone(), at: now, was: text(was), restore });
            };
            match (&record.step, next) {
                (Step::Restore { name, .. }, Next::Done(_)) => forget.push(name.clone()),
                // 戻せなかったものは、一覧に残っている
                (Step::Restore { .. }, _) => {}
                (Step::Replace { to, .. }, Next::Done(did)) => {
                    if let Some(found) = did.old {
                        keep(found, did.changed, to);
                    }
                }
                (Step::Replace { to, .. }, Next::Restored(Some(found)) | Next::Redecide(Some(found))) => keep(found, true, to),
                (Step::SetAside { path, .. }, Next::Done(did)) => {
                    if let Some(found) = did.old {
                        keep(found, did.changed, path);
                    }
                }
                (Step::SetAside { path, .. } | Step::Junk { path, .. }, Next::Restored(Some(found)) | Next::Redecide(Some(found))) => {
                    keep(found, true, path)
                }
                (Step::Trash { .. }, Next::Done(_)) => trashed.extend(id),
                (Step::Move { from, to, .. }, Next::Done(_)) if parent(from) == parent(to) => {
                    let name = to.file_name().and_then(|n| n.to_str());
                    renamed.extend(id.zip(name.map(String::from)));
                }
                _ => {}
            }
        }
        // 中にあったものの行も。控えは件の数だけ大きいので、使うときだけ読む
        let rows =
            if trashed.is_empty() && renamed.is_empty() { Default::default() } else { self.store.space(self.folders[i].area).rows()? };
        let mut at = 0;
        while at < trashed.len() {
            let inside: Vec<Id> = rows
                .iter()
                .filter(|(id, row)| row.spot.parent.as_ref() == Some(&trashed[at]) && !trashed.contains(id))
                .map(|(id, _)| id.clone())
                .collect();
            trashed.extend(inside);
            at += 1;
        }
        // 控えの名前だけを合わせる。古いままだと、番号を付けてどいてもらった名前を、本人が変えたと読んで送る
        let renamed: Vec<_> = renamed
            .into_iter()
            .filter_map(|(id, name)| {
                let mut row = rows.get(&id)?.clone();
                row.spot.name = name;
                Some((id, row))
            })
            .collect();
        // 何も起きていないと分かる記録は、消してよい。次の見直しで決め直す
        let mut stuck = false;
        for (no, record, _) in &recovered.failed {
            if self.nothing_happened(i, record).map_err(halt)? {
                done.push(*no);
            } else {
                stuck = true;
            }
        }
        self.store.space(self.folders[i].area).apply(&Change {
            put: &renamed,
            remove: &trashed,
            old: &old,
            forget_old: &forget,
            done: &done,
            ..Change::default()
        })?;
        if stuck {
            return Err(Halt::Folder(Stop::Recovery));
        }
        self.folders[i].recovered = true;
        Ok(())
    }

    fn nothing_happened(&self, i: usize, record: &Record) -> io::Result<bool> {
        let disk = &self.folders[i].disk;
        let ino = |path: &Path| Ok::<_, io::Error>(disk.stat(path)?.map(|(_, s)| s.ino));
        Ok(match &record.step {
            Step::Place { file, to } => ino(to)? != Some(file.stat.ino),
            Step::Replace { file, to, .. } => {
                ino(&own(Part::Old, &file.name))?.is_none_or(|x| x == file.stat.ino) && ino(to)? != Some(file.stat.ino)
            }
            Step::Move { from, before, .. } => ino(from)? == Some(before.stat.ino),
            Step::Swap { from, to, before, other, .. } => ino(from)? == Some(before.stat.ino) && ino(to)? == Some(other.stat.ino),
            Step::Restore { name, ino: want, .. } => ino(&own(Part::Old, name))? == Some(*want),
            Step::Trash { path, all } => {
                let was = all.iter().find(|(p, _)| p == path).map(|(_, b)| b.stat.ino);
                was.is_some() && ino(path)? == was
            }
            Step::SetAside { name, .. } | Step::Junk { name, .. } => ino(&own(Part::Old, name))?.is_none(),
            Step::Mode { .. } | Step::MakeDir { .. } => true,
        })
    }

    /// `old/` の一覧を片づける。`Journal` に残った記録のないものだけを触る
    pub(crate) fn tidy_old(&mut self, i: usize, now: i64, report: &mut Report) -> Result<(), Halt> {
        let area = self.folders[i].area;
        let space = self.store.space(area);
        let open = space.journal().open().map_err(halt)?;
        for left in space.olds()? {
            // まだ続きのある記録が使っている
            if open.iter().any(|(_, r)| matches!(&r.step, Step::Restore { name, .. } if *name == left.old.name)) {
                continue;
            }
            let done = if left.restore { self.restore(i, now, &left, report) } else { self.sweep(i, now, &left, report) };
            match done {
                Ok(()) => {}
                Err(Fail::Halt(halt)) => return Err(halt),
                Err(Fail::One(_)) => {
                    self.folders[i].recovered = false;
                    report.notes.push(Note { area, path: left.was.clone(), why: Why::NotRestored });
                }
            }
        }
        Ok(())
    }

    fn sweep(&mut self, i: usize, now: i64, left: &Left, report: &mut Report) -> Result<(), Fail> {
        let Some(hash) = left.old.hash else { return self.keep(i, left.clone()) };
        match self.with_writer(i, |w| w.sweep(&left.old, hash, left.at, now))? {
            Swept::Wait => Ok(()),
            Swept::Removed => {
                report.done += 1;
                self.forget(i, &left.old.name)
            }
            Swept::Gone => self.forget(i, &left.old.name),
            // 本人のものかもしれないので、戻す
            Swept::Kept => {
                report.done += 1;
                self.keep(i, left.clone())
            }
        }
    }

    fn keep(&mut self, i: usize, mut left: Left) -> Result<(), Fail> {
        left.restore = true;
        self.apply(i, &Change { old: std::slice::from_ref(&left), ..Change::default() })
    }

    fn forget(&mut self, i: usize, name: &str) -> Result<(), Fail> {
        self.apply(i, &Change { forget_old: &[name.to_string()], ..Change::default() })
    }

    fn restore(&mut self, i: usize, now: i64, left: &Left, report: &mut Report) -> Result<(), Fail> {
        let folder = &self.folders[i];
        let Some((sort, stat)) = folder.disk.stat(&left.old.path())? else { return self.forget(i, &left.old.name) };
        let mut found = left.old.clone();
        if stat.ino != found.stat.ino {
            found = Old { hash: None, stat, ..found };
            return self.keep(i, Left { old: found, ..left.clone() });
        }
        // 読めれば、いまの中身にする
        if sort == Sort::File
            && let Some((hash, _)) = folder.disk.hash(&left.old.path())?
        {
            found.hash = Some(hash);
        }
        let was = PathBuf::from(&left.was);
        let dir = parent(&was);
        // 元のフォルダがなければ、そろえるフォルダのいちばん上に
        let dir = match folder.disk.stat(dir) {
            _ if dir.as_os_str().is_empty() => PathBuf::new(),
            Ok(Some((Sort::Dir, _))) => dir.to_path_buf(),
            _ => PathBuf::new(),
        };
        let names = folder.disk.list(&dir)?.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        let taken: HashSet<String> = names.iter().filter_map(|n| n.to_str()).map(key).collect();
        let name = normal(was.file_name().and_then(|n| n.to_str()).unwrap_or_default());
        let name = conflict(&name, now + folder.settings.offset, |k| taken.contains(k));
        let to = dir.join(name);
        let note = left.id.clone().unwrap_or_default();
        match self.with_writer(i, |w| w.restore(&note, &found, &to))? {
            Outcome::Done(did) => {
                report.done += 1;
                self.apply(i, &Change { forget_old: std::slice::from_ref(&left.old.name), done: &[did.no], ..Change::default() })
            }
            Outcome::Differs(_) => {
                report.notes.push(Note { area: self.folders[i].area, path: left.was.clone(), why: Why::NotRestored });
                Ok(())
            }
        }
    }
}

//! 控えの件が、いまのフォルダのどれなのかを見分ける。
//!
//! 「消えた」と「見えない」を分ける。迷うものは、全部「見えない」にする。

use crate::name::{ignored, key, normal};
use crate::node::Kind;
use crate::state::{Entry, Row, Rows, Scan, Sort};
use crate::{Hash, Id};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Same,
    Changed,
    /// 書いている途中か、中身を読まないと決められない
    Wait,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Here {
    At {
        entry: usize,
        moved: bool,
        look: Look,
    },
    /// 本当にない
    Absent,
    /// 見えない。何もしない
    Hidden,
}

pub struct Seen<'a> {
    pub of: HashMap<&'a Id, Here>,
    /// 一覧の順に、どの件か
    pub item: Vec<Option<&'a Id>>,
    /// 中身を読んでほしいもの
    pub read: Vec<usize>,
    /// 番号の違う同じ名前のフォルダに替わり、入っていたものが1つも見つからないフォルダ。
    /// 中につないだディスクが外れて、つなぐ先の空のフォルダが見えているだけかもしれない
    pub emptied: HashSet<&'a Id>,
}

/// 時刻が、見た時刻に近すぎる。そのあと同じ時刻のうちに書き換わったかもしれない
pub fn too_close(ctime: i64, seen: i64) -> bool {
    ctime != 0 && (seen - ctime).abs() < 2000
}

fn fits(row: &Row, entry: &Entry) -> bool {
    entry.sort == if row.node.kind == Kind::Dir { Sort::Dir } else { Sort::File }
}

fn look(row: &Row, entry: &Entry) -> Look {
    let Some(blob) = &row.blob else { return Look::Same };
    if !entry.calm {
        return Look::Wait;
    }
    match entry.hash {
        Some(hash) if hash == blob.hash => Look::Same,
        Some(_) => Look::Changed,
        None if entry.stat == row.spot.stat && !too_close(entry.stat.ctime, row.spot.seen) => Look::Same,
        None => Look::Wait,
    }
}

struct Finder<'a> {
    rows: &'a Rows,
    scan: &'a Scan,
    inside: HashMap<Option<usize>, Vec<usize>>,
    children: HashMap<Option<&'a Id>, Vec<&'a Id>>,
    found: HashMap<&'a Id, usize>,
    item: Vec<Option<&'a Id>>,
    /// 番号ごとの、その番号を記録している行
    claims: HashMap<u64, Vec<&'a Id>>,
    /// もう片方のまとまりの行が、番号ごとに記録している、いちばん新しい [`when`]
    beside: HashMap<u64, (i64, i64)>,
}

/// その番号を、いつ記録したか。ctime が同じ（粗い時刻、取れずに 0）なら、行を見た時刻で比べる
fn when(row: &Row) -> (i64, i64) {
    (row.spot.stat.ctime, row.spot.seen)
}

impl<'a> Finder<'a> {
    /// この行の番号を、別の行が、あとから自分のものとして記録している。この行のファイルは、もうその番号にない
    /// （上へ動かされて、別の件になった）。番号でも中身でも結び付けない。消したことになるほうが、
    /// 別の中身で上書きするより、失わない。
    /// あとの行が記録した場所にまだあるなら、ハードリンクかもしれないので、そのまま
    fn outdated(&self, id: &Id) -> bool {
        let row = &self.rows[id];
        let (ino, mine) = (row.spot.stat.ino, when(row));
        ino != 0
            && (self.beside.get(&ino).is_some_and(|&other| other > mine)
                || self.claims.get(&ino).into_iter().flatten().any(|&c| when(&self.rows[c]) > mine && !self.stays(c)))
    }
    /// まだ結び付いていない項目の番号を、ほかの件が自分のものとして記録している。中身が同じでも、移したものではない
    /// （写して上書きしたあと、名前を変えたものは、上書きされた件のもの）
    fn owned(&self, ino: u64) -> bool {
        ino != 0 && (self.beside.contains_key(&ino) || self.claims.get(&ino).into_iter().flatten().any(|&c| self.found.contains_key(c)))
    }
    /// 記録した場所に、記録した番号のままある
    fn stays(&self, id: &Id) -> bool {
        let spot = &self.rows[id].spot;
        self.found.get(id).is_some_and(|&e| {
            let entry = &self.scan[e];
            entry.stat.ino == spot.stat.ino
                && entry.name.as_ref() == Some(&spot.name)
                && entry.up.and_then(|u| self.item[u]) == spot.parent.as_ref()
        })
    }
    fn pair(&mut self, id: &'a Id, entry: usize) {
        self.found.insert(id, entry);
        self.item[entry] = Some(id);
        if self.scan[entry].sort == Sort::Dir {
            self.by_name(Some(id), Some(entry));
        }
    }
    /// 同じフォルダの、同じ名前。番号が替わっていても、中身を直したものとみなす（別名で書いて置き換えるアプリがある）
    fn by_name(&mut self, dir: Option<&'a Id>, at: Option<usize>) {
        let (Some(ids), Some(entries)) = (self.children.get(&dir).cloned(), self.inside.get(&at).cloned()) else { return };
        // そのままの名前から。NFC と NFD で同じ字の2つが並んでいると、そろえた名前では取り違える
        for shape in [|name: &str| name.to_string(), normal, key] {
            let mut names: HashMap<String, usize> = HashMap::new();
            for &e in entries.iter().filter(|&&e| self.item[e].is_none()) {
                if let Some(name) = &self.scan[e].name {
                    names.entry(shape(name)).or_insert(e);
                }
            }
            for id in &ids {
                let row = &self.rows[*id];
                if self.found.contains_key(id) || names.is_empty() {
                    continue;
                }
                let name = shape(&row.spot.name);
                if let Some(&e) = names.get(&name).filter(|&&e| fits(row, &self.scan[e])) {
                    names.remove(&name);
                    self.pair(id, e);
                }
            }
        }
    }
    fn left(&self) -> Vec<&'a Id> {
        self.rows.keys().filter(|id| !self.found.contains_key(id)).collect()
    }
}

pub fn find<'a>(rows: &'a Rows, scan: &'a Scan) -> Seen<'a> {
    find_beside(rows, scan, None)
}

/// [`find`] と同じ。`other` は、もう片方のまとまりの控え。そちらへ上に動かした行を、見分けるのに使う。
/// 番号はディスクごとなので、2つのフォルダが同じディスクにあるときだけ渡す
pub fn find_beside<'a>(rows: &'a Rows, scan: &'a Scan, other: Option<&Rows>) -> Seen<'a> {
    let mut inside: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for (i, e) in scan.iter().enumerate() {
        inside.entry(e.up).or_default().push(i);
    }
    let mut children: HashMap<Option<&Id>, Vec<&Id>> = HashMap::new();
    for (id, row) in rows {
        children.entry(row.spot.parent.as_ref()).or_default().push(id);
    }
    let mut claims: HashMap<u64, Vec<&Id>> = HashMap::new();
    for (id, row) in rows {
        claims.entry(row.spot.stat.ino).or_default().push(id);
    }
    let mut beside: HashMap<u64, (i64, i64)> = HashMap::new();
    for row in other.into_iter().flat_map(Rows::values) {
        let newest = beside.entry(row.spot.stat.ino).or_insert(when(row));
        *newest = when(row).max(*newest);
    }
    let item = vec![None; scan.len()];
    let mut f = Finder { rows, scan, inside, children, found: HashMap::new(), item, claims, beside };
    f.by_name(None, None);

    let mut read = HashSet::new();
    let mut hidden: HashSet<&Id> = HashSet::new();
    if f.found.len() < rows.len() {
        // ファイルの番号で。フォルダが見つかると、その中は名前で見つかる
        let mut numbers: HashMap<u64, Vec<&Id>> = HashMap::new();
        for id in f.left() {
            numbers.entry(rows[id].spot.stat.ino).or_default().push(id);
        }
        for (e, entry) in scan.iter().enumerate() {
            for &id in numbers.get(&entry.stat.ino).filter(|_| entry.stat.ino != 0).into_iter().flatten() {
                let row = &rows[id];
                if f.item[e].is_some() || f.found.contains_key(id) || !fits(row, entry) || f.outdated(id) {
                    continue;
                }
                let (old, new) = (row.spot.stat, entry.stat);
                if row.node.kind == Kind::File && old.size != new.size && old.mtime != new.mtime {
                    // 番号の使い回しかもしれない
                    match (entry.hash, &row.blob) {
                        (Some(hash), Some(blob)) if hash == blob.hash => {}
                        (Some(_), _) => continue,
                        (None, _) => {
                            read.insert(e);
                            hidden.insert(id);
                            continue;
                        }
                    }
                }
                // 送らない名前に変えただけなら、消したことにしない
                if entry.name.as_deref().is_none_or(ignored) {
                    hidden.insert(id);
                    continue;
                }
                f.pair(id, e);
            }
        }
        // 中身で。1つに決まるときだけ
        let mut contents: HashMap<Hash, (Vec<&Id>, Vec<usize>)> = HashMap::new();
        let mut sizes: HashMap<u64, Vec<&Id>> = HashMap::new();
        for id in f.left() {
            if let Some(blob) = rows[id].blob.as_ref().filter(|_| !f.outdated(id)) {
                contents.entry(blob.hash).or_default().0.push(id);
                sizes.entry(blob.size).or_default().push(id);
            }
        }
        for (e, entry) in scan.iter().enumerate() {
            if entry.sort != Sort::File || f.item[e].is_some() || entry.name.as_deref().is_none_or(ignored) || f.owned(entry.stat.ino) {
                continue;
            }
            match entry.hash {
                Some(hash) => {
                    if let Some(both) = contents.get_mut(&hash) {
                        both.1.push(e);
                    }
                }
                // 移したものかもしれないので、読むまで待つ
                None => hidden.extend(sizes.get(&entry.stat.size).into_iter().flatten()),
            }
        }
        let mut sure: Vec<_> =
            contents.into_values().filter(|(ids, es)| ids.len() == 1 && es.len() == 1).map(|(ids, es)| (ids[0], es[0])).collect();
        sure.sort();
        for (id, e) in sure {
            if !hidden.contains(id) {
                f.pair(id, e);
            }
        }
    }

    let mut of: HashMap<&Id, Here> = HashMap::new();
    for (&id, &e) in &f.found {
        let (row, entry) = (&rows[id], &scan[e]);
        let up = entry.up.and_then(|u| f.item[u]);
        let moved = up != row.spot.parent.as_ref()
            || entry.up.is_some() && up.is_none()
            || entry.name.as_ref().is_none_or(|n| *n != row.spot.name && normal(n) != normal(&row.spot.name));
        let look = look(row, entry);
        if look == Look::Wait && entry.calm {
            read.insert(e);
        }
        of.insert(id, Here::At { entry: e, moved, look });
    }
    for id in f.left() {
        absent(id, &f, &hidden, &mut of);
    }
    for (e, entry) in scan.iter().enumerate() {
        let fresh = f.item[e].is_none() && entry.sort == Sort::File && entry.calm && entry.hash.is_none();
        if fresh && !entry.name.as_deref().is_none_or(ignored) {
            read.insert(e);
        }
    }
    let mut read: Vec<_> = read.into_iter().collect();
    read.sort();
    let emptied = f.found.iter().filter(|&(&id, &e)| {
        let (old, new) = (rows[id].spot.stat.ino, scan[e].stat.ino);
        let mut inside = f.children.get(&Some(id)).into_iter().flatten().peekable();
        let swapped = scan[e].sort == Sort::Dir && old != 0 && new != 0 && old != new;
        swapped && inside.peek().is_some() && inside.all(|c| f.found.get(c).is_none_or(|&c| scan[c].up != Some(e)))
    });
    let emptied = emptied.map(|(id, _)| *id).collect();
    Seen { of, item: f.item, read, emptied }
}

/// 見つからなかった件が、「ない」のか「見えない」のか
fn absent<'a>(id: &'a Id, f: &Finder<'a>, hidden: &HashSet<&'a Id>, of: &mut HashMap<&'a Id, Here>) -> Here {
    if let Some(&known) = of.get(id) {
        return known;
    }
    // 控えが壊れて輪になっていても、止まるように
    of.insert(id, Here::Hidden);
    let spot = &f.rows[id].spot;
    let dir = match &spot.parent {
        None => Ok(None),
        Some(parent) => match (f.rows.get_key_value(parent), f.found.get(parent)) {
            (_, Some(&e)) => Ok(Some(e)),
            (Some((parent, _)), None) => Err(absent(parent, f, hidden, of)),
            // 控えからフォルダを外すのは、フォルダがなかったときだけ
            (None, None) => Err(Here::Absent),
        },
    };
    let here = match dir {
        _ if hidden.contains(id) => Here::Hidden,
        Err(parent) => parent,
        Ok(Some(e)) if f.scan[e].unread => Here::Hidden,
        Ok(at) => {
            let want = key(&spot.name);
            let replaced = f.inside.get(&at).into_iter().flatten().any(|&e| {
                let entry = &f.scan[e];
                matches!(entry.sort, Sort::Link | Sort::Other) && entry.name.as_ref().is_some_and(|n| key(n) == want)
            });
            if replaced { Here::Hidden } else { Here::Absent }
        }
    };
    of.insert(id, here);
    here
}

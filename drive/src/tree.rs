//! サーバーの件から、フォルダをどういう形にするかを決める。
//!
//! 件は1つずつ別々に届くので、そのままでは木にならないことがある（親がない、輪になる、同じ名前が2つ）。
//! どの端末でも、同じ件からは同じ形になるようにする。

use crate::Id;
use crate::name::{Os, ignored, key, numbered_from, on_disk};
use crate::node::Kind;
use crate::state::{Live, Server, There};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// 親がどこにもないものを入れるフォルダ。どの端末が作っても1つになるように、ID を決めておく
pub const LOST: &str = "eisdrive-lost";
pub const LOST_NAME: &str = "戻したもの";

/// 置かない訳
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// 同じ名前になったので、名前が決まるのを待つ（中のものも）
    Wait,
    /// 親が決まらないので、待つ（中のものも）。どのフォルダの件か分からない
    Orphan,
    /// 道が長すぎる
    Long,
    /// 送らない決まりの名前
    Ignored,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Want<'a> {
    pub parent: Option<&'a str>,
    /// ディスクでの名前。件の数だけあるので、サーバーの名前と同じなら借りる
    pub name: Cow<'a, str>,
    pub depth: usize,
    pub not: Option<Why>,
}

#[derive(Clone, Copy, Debug)]
pub struct Place {
    pub os: Os,
    /// そろえるフォルダまでの道の長さ
    pub root: usize,
    /// 道の全部の長さの上限（Windows は UTF-16 の数、ほかはバイト）
    pub path: usize,
}

#[derive(Default)]
pub struct Tree<'a> {
    pub want: HashMap<&'a str, Want<'a>>,
    /// 同じ名前になったので、名前を変えて書くもの
    pub rename: BTreeMap<Id, String>,
    /// 作り直すフォルダ
    pub revive: BTreeSet<Id>,
}

#[derive(Clone, Copy, PartialEq)]
enum Up<'a> {
    In(Option<&'a str>),
    Wait,
}

/// `known`：消えていても、この端末が控えに持っているフォルダか
pub fn resolve<'a>(server: &'a Server, known: impl Fn(&Id) -> bool, place: Place) -> Tree<'a> {
    resolve_outside(server, known, place, |_| false)
}

/// [`resolve`] と同じ。`outside`：オフで外れる件か。名前の取り合いには入れるが、
/// その件のために「戻したもの」は作らない（置かないので）
pub fn resolve_outside<'a>(server: &'a Server, known: impl Fn(&Id) -> bool, place: Place, outside: impl Fn(&str) -> bool) -> Tree<'a> {
    let mut tree = Tree::default();
    let live: BTreeMap<&str, &Live> = server.iter().filter_map(|(id, t)| Some((id.as_str(), t.as_live()?))).collect();
    let lost = live.get(LOST).is_some_and(|l| l.node.kind == Kind::Dir);

    // 親を決める
    let mut up: BTreeMap<&str, Up> = BTreeMap::new();
    for (&id, l) in &live {
        let at = match &l.node.parent {
            None => Up::In(None),
            Some(p) => match server.get(p) {
                Some(There::Live(d)) if d.node.kind == Kind::Dir => Up::In(Some(p)),
                Some(There::Strange) => Up::Wait,
                _ if id == LOST => Up::In(None),
                // 消えたフォルダは、外れる件のためには戻さない
                Some(There::Gone(_)) if known(p) && outside(id) => Up::Wait,
                Some(There::Gone(_)) | None if known(p) => {
                    tree.revive.insert(p.clone());
                    Up::Wait
                }
                _ if lost => Up::In(Some(LOST)),
                _ if outside(id) => Up::Wait,
                _ => {
                    tree.revive.insert(LOST.into());
                    Up::Wait
                }
            },
        };
        up.insert(id, at);
    }
    // 輪は、中で ID がいちばん小さいものを、いちばん上に出す
    let mut done: HashSet<&str> = HashSet::new();
    for &start in live.keys() {
        let mut path: Vec<&str> = Vec::new();
        let mut on: HashSet<&str> = HashSet::new();
        let mut at = Some(start);
        while let Some(id) = at.filter(|id| !done.contains(id)) {
            if !on.insert(id) {
                let from = path.iter().position(|p| *p == id).unwrap_or(0);
                let least = path[from..].iter().min().copied().unwrap_or(id);
                up.insert(least, Up::In(None));
                break;
            }
            path.push(id);
            at = match up.get(id) {
                Some(Up::In(parent)) => *parent,
                _ => None,
            };
        }
        done.extend(path);
    }
    // 件の数だけの一時的な表は、要らなくなったら捨てる
    drop(done);

    let mut inside: BTreeMap<Option<&str>, Vec<&str>> = BTreeMap::new();
    for (&id, at) in &up {
        match at {
            Up::In(parent) => inside.entry(*parent).or_default().push(id),
            Up::Wait => drop(tree.want.insert(id, Want { parent: None, name: Cow::Borrowed(""), depth: 0, not: Some(Why::Orphan) })),
        }
    }
    // 上から順に、名前と道の長さを決める
    let units = |s: &str| if place.os == Os::Windows { s.encode_utf16().count() } else { s.len() };
    let mut dirs: Vec<(Option<&str>, usize, usize, Option<Why>)> = vec![(None, place.root, 0, None)];
    dirs.extend(up.iter().filter(|(_, at)| **at == Up::Wait).map(|(id, _)| (Some(*id), 0, 0, Some(Why::Orphan))));
    drop(up);
    while let Some((dir, length, depth, not)) = dirs.pop() {
        let Some(mut ids) = inside.remove(&dir) else { continue };
        ids.sort_by_key(|id| (live[id].node.made, *id));
        let keys: Vec<String> = ids.iter().map(|id| key(&live[id].node.name)).collect();
        // 名前が重なるまで要らないので、重なってから作る
        let mut taken: Option<HashSet<String>> = None;
        let mut held: HashSet<&str> = HashSet::new();
        let mut next: HashMap<&str, u32> = HashMap::new();
        for (id, k) in ids.into_iter().zip(&keys) {
            let node = &live[id].node;
            let name = on_disk(&node.name, place.os, id);
            let length = length + 1 + units(&name);
            let not = if !held.insert(k) {
                let taken = taken.get_or_insert_with(|| keys.iter().cloned().collect());
                let new = numbered_from(&node.name, next.entry(&node.name).or_insert(2), |k| taken.contains(k));
                taken.insert(key(&new));
                tree.rename.insert(id.into(), new);
                Some(not.unwrap_or(Why::Wait))
            } else if ignored(&node.name) {
                Some(not.unwrap_or(Why::Ignored))
            } else if length > place.path {
                Some(not.unwrap_or(Why::Long))
            } else {
                not
            };
            let name = if name == node.name { Cow::Borrowed(node.name.as_str()) } else { Cow::Owned(name) };
            tree.want.insert(id, Want { parent: dir, name, depth, not });
            dirs.push((Some(id), length, depth + 1, not));
        }
    }
    tree
}

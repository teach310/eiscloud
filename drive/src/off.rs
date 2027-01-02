//! 選択型同期：オフのフォルダと、それで外れるもの。決まりは docs/eisdrive.md の「選択型同期」。

use crate::Id;
use crate::node::Kind;
use crate::state::{Rows, Server, There};
use crate::tree::LOST;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// 手元に、外れるものがまだある
    Removing,
    /// 外し終わった
    Removed,
}

/// オフのフォルダの件と、その段階。空なら、全部そろえる
pub type Off = BTreeMap<Id, Stage>;

/// 外れるもの：自分か、親をたどった先のどれかがオフの件
#[derive(Default)]
pub struct Outside<'a> {
    all: HashSet<&'a str>,
    /// 外し終わったフォルダと、その中
    done: HashSet<&'a str>,
    /// 外している途中のフォルダごとの、そのフォルダと中のもの
    removing: Vec<(&'a str, HashSet<&'a str>)>,
}

impl<'a> Outside<'a> {
    /// 親は、サーバーの姿でたどる。サーバーで生きていない件（ない、読めない、消えた、答えの件）は、控えの親でたどる（消すより、残すほうに倒れる）
    pub fn of(server: &'a Server, rows: &'a Rows, off: &'a Off) -> Outside<'a> {
        let mut out = Outside::default();
        if off.is_empty() {
            return out;
        }
        let mut inside: HashMap<&str, Vec<&str>> = HashMap::new();
        for (id, there) in server {
            let Some(parent) = there.as_live().and_then(|l| l.node.parent.as_ref()) else { continue };
            inside.entry(parent).or_default().push(id);
            // 親がどこにもないものは、「戻したもの」に入る（[`crate::tree::resolve`]）
            let folder = match server.get(parent) {
                Some(There::Live(d)) => d.node.kind == Kind::Dir,
                Some(There::Strange) => true,
                _ => rows.get(parent).is_some_and(|r| r.node.kind == Kind::Dir),
            };
            if !folder && id != LOST {
                inside.entry(LOST).or_default().push(id);
            }
        }
        for (id, row) in rows {
            if let (None, Some(parent)) = (server.get(id).and_then(There::as_live), &row.node.parent) {
                inside.entry(parent).or_default().push(id);
            }
        }
        for (root, stage) in off {
            let mut under: HashSet<&str> = HashSet::from([root.as_str()]);
            let mut left = vec![root.as_str()];
            // 輪があっても、1件は1回だけ
            while let Some(dir) = left.pop() {
                left.extend(inside.get(dir).into_iter().flatten().filter(|id| under.insert(id)));
            }
            out.all.extend(&under);
            match stage {
                Stage::Removed => out.done.extend(&under),
                Stage::Removing => out.removing.push((root, under)),
            }
        }
        out
    }
    /// 外れるものか
    pub fn has(&self, id: &str) -> bool {
        self.all.contains(id)
    }
    /// 外し終わったフォルダのものか。手元に新しくできたものを、つながない
    pub fn done(&self, id: &str) -> bool {
        self.done.contains(id)
    }
    /// 外している途中のフォルダのうち、手元（`here`）に何も残っていないもの
    pub fn cleared(&self, here: &HashSet<&str>) -> BTreeSet<Id> {
        let empty = self.removing.iter().filter(|(_, under)| under.iter().all(|id| !here.contains(id)));
        empty.map(|(root, _)| (*root).into()).collect()
    }
}

/// 控えに、外れないものがあるか。[`crate::gate::Known::rows`] には、これを渡す
/// （外れるものだけが手元からなくなって、フォルダが空になるのは、おかしくない）
pub fn remains(server: &Server, rows: &Rows, off: &Off) -> bool {
    let outside = Outside::of(server, rows, off);
    rows.keys().any(|id| !outside.has(id))
}

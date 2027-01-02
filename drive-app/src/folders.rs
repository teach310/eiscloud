//! 設定画面のフォルダの一覧と、オン・オフの切り替えの決まり。OS にも時計にも触らない。
//! 決まりは docs/eisdrive.md の「回すアプリ」の「フォルダの一覧と切り替え」。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use eisdrive::Id;
use eisdrive::name::{Os, key};
use eisdrive::node::Kind;
use eisdrive::off::{Off, Stage};
use eisdrive::state::{Live, Server, There};
use eisdrive::tree::{LOST, Place, resolve_outside};
use eisdrive_menu::Reason;
use eisdrive_sync::{Area, Books};

/// オンに戻すときに、ディスクに残す空き（1GB）。大きくすると、空きが数GBの Mac で、小さなフォルダも戻せなくなる
pub const RESERVE: u64 = 1_000_000_000;

/// フォルダの様子
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Switch {
    On,
    /// 外し終わった
    Off,
    /// 外している途中
    Removing,
    /// 上のフォルダがオフなのでオフ。切り替えられない
    UpperOff,
}

/// 一覧の1行
#[derive(Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: Id,
    /// 一覧にある、入っているフォルダ。いちばん上なら None
    pub parent: Option<Id>,
    /// ログにも標準出力にも出さない
    pub name: String,
    pub switch: Switch,
    /// 中のファイルの大きさの合計（下のフォルダも含む）
    pub size: u64,
}

/// 名前は出さない
impl fmt::Debug for Folder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Folder { id, parent, name: _, switch, size } = self;
        f.debug_struct("Folder").field("id", id).field("parent", parent).field("switch", switch).field("size", size).finish()
    }
}

/// 一覧を渡せない理由
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Closed {
    /// 本人が一時停止している
    Paused,
    /// 同期が止まっている
    Stopped(Reason),
    /// はじめの同期が終わっていない
    NotReady,
    /// 手元の記録を読み書きできない
    Records,
}

/// まとまり1つの一覧
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AreaFolders {
    pub area: Area,
    /// 入っているフォルダが、必ず先に来る。同じフォルダの中は名前の順。Err は、いまは変えられない
    pub folders: Result<Vec<Folder>, Closed>,
}

/// 設定にあるまとまりの全部。「自分だけ」が先
pub type Listing = Vec<AreaFolders>;

/// 切り替えられなかった理由
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// はじめの同期が終わっていない
    NotReady,
    /// もうないフォルダ
    Gone,
    /// 上のフォルダがオフ
    UpperOff,
    /// 空きが足りない。`need` は、取ってくる分に [`RESERVE`] を足したもの
    NoSpace { need: u64, free: u64 },
    /// ディスクの空きを調べられない
    SpaceUnknown,
    /// 手元の記録を読み書きできない
    Records,
    /// いまは同期が動いていない
    NotRunning,
}

/// 切り替えの頼み1つの結果
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Switched {
    pub area: Area,
    pub id: Id,
    pub on: bool,
    pub result: Result<(), Refused>,
}

/// 親は、オフで外れるものを決めるとき（[`eisdrive::off::Outside`]）と同じで、サーバーの姿でたどる。
/// サーバーで生きていない件は、控えの親でたどる
fn inside(books: &Books) -> HashMap<&str, Vec<&str>> {
    let mut inside: HashMap<&str, Vec<&str>> = HashMap::new();
    let live = books.server.iter().filter_map(|(id, t)| Some((id, t.as_live()?.node.parent.as_ref()?)));
    let rows = books.rows.iter().filter(|(id, _)| books.server.get(*id).and_then(There::as_live).is_none());
    for (id, parent) in live.chain(rows.filter_map(|(id, r)| Some((id, r.node.parent.as_ref()?)))) {
        inside.entry(parent).or_default().push(id);
    }
    inside
}

/// `roots` の下にあるもの。`roots` のものは、ほかの `roots` の下にあるときだけ入る
fn below<'a>(inside: &HashMap<&'a str, Vec<&'a str>>, roots: impl Iterator<Item = &'a str>) -> HashSet<&'a str> {
    let mut left: Vec<&str> = roots.collect();
    let mut below = HashSet::new();
    // 輪があっても、1件は1回だけ
    let mut seen: HashSet<&str> = HashSet::new();
    while let Some(dir) = left.pop() {
        if seen.insert(dir) {
            for &id in inside.get(dir).into_iter().flatten() {
                below.insert(id);
                left.push(id);
            }
        }
    }
    below
}

/// 切り替えられるのは、サーバーの姿で生きているフォルダだけ。まとまり全体と「戻したもの」は違う
fn folder<'a>(server: &'a Server, id: &str) -> Option<&'a Live> {
    server.get(id).and_then(There::as_live).filter(|l| l.node.kind == Kind::Dir && id != LOST)
}

/// 切り替えてよいか
pub fn check(books: &Books, id: &str) -> Result<(), Refused> {
    folder(&books.server, id).ok_or(Refused::Gone)?;
    if under_other_off(&inside(books), books, id) {
        return Err(Refused::UpperOff);
    }
    Ok(())
}

/// ほかのオフのフォルダの下にある
fn under_other_off(inside: &HashMap<&str, Vec<&str>>, books: &Books, id: &str) -> bool {
    below(inside, books.off.keys().filter(|root| *root != id).map(String::as_str)).contains(id)
}

/// 一覧。「戻したもの」は行にせず、中のフォルダをいちばん上に並べる。消えたフォルダは、オフの記録があっても出さない
pub fn list(books: &Books) -> Vec<Folder> {
    // 親のないもの、輪は、フォルダに置くときと同じ形にする。件を作り直す分は、要らない
    let place = Place { os: Os::Linux, root: 0, path: usize::MAX };
    let tree = resolve_outside(&books.server, |_| false, place, |_| true);
    let parent = |id: &str| tree.want.get(id).and_then(|w| w.parent).filter(|p| folder(&books.server, p).is_some());

    let mut sizes: HashMap<&str, u64> = HashMap::new();
    for (id, there) in &books.server {
        let Some(blob) = there.as_live().and_then(|l| l.blob.as_ref()) else { continue };
        let mut at = parent(id);
        // 輪は切ってあるので、いちばん上で終わる
        while let Some(dir) = at {
            let size = sizes.entry(dir).or_default();
            *size = size.saturating_add(blob.size);
            at = parent(dir);
        }
    }

    // 親ごとに、名前の順。同じ名前なら ID の順
    let mut children: BTreeMap<Option<&str>, BTreeSet<(String, &str, &str)>> = BTreeMap::new();
    for id in books.server.keys() {
        let Some(live) = folder(&books.server, id) else { continue };
        let name = live.node.name.as_str();
        children.entry(parent(id)).or_default().insert((key(name), name, id));
    }

    let inside = inside(books);
    let below = below(&inside, books.off.keys().map(String::as_str));
    let mut out = Vec::new();
    // 深いフォルダでスタックがあふれないように、くり返しでたどる。後ろから積むと、前から出る
    let mut left: Vec<(Option<&str>, &str, &str)> = Vec::new();
    let mut push = |left: &mut Vec<_>, dir| {
        let found = children.remove(&dir).into_iter().flatten().rev();
        left.extend(found.map(|(_, name, id)| (dir, name, id)));
    };
    push(&mut left, None);
    while let Some((dir, name, id)) = left.pop() {
        // 自分もオフなら、ほかのオフの下にあるかで決める（親が輪になっていても、自分のせいにしない）。[`check`] と同じ
        let upper = match books.off.contains_key(id) {
            true => under_other_off(&inside, books, id),
            false => below.contains(id),
        };
        let switch = match books.off.get(id) {
            _ if upper => Switch::UpperOff,
            Some(Stage::Removing) => Switch::Removing,
            Some(Stage::Removed) => Switch::Off,
            None => Switch::On,
        };
        let size = sizes.get(id).copied().unwrap_or(0);
        out.push(Folder { id: id.into(), parent: dir.map(Into::into), name: name.into(), switch, size });
        push(&mut left, Some(id));
    }
    out
}

/// まだ手元にない、取ってくる中身の大きさ。`off` のとおりにしたとき。`only` があれば、その下の分だけ
fn missing(books: &Books, inside: &HashMap<&str, Vec<&str>>, off: &Off, only: Option<&str>) -> u64 {
    // オフのフォルダは中身を持たないので、その下だけを数えれば足りる
    let skipped = below(inside, off.keys().map(String::as_str));
    let wanted = only.map(|root| below(inside, std::iter::once(root)));
    let files = books.server.iter().filter_map(|(id, t)| Some((id.as_str(), t.as_live()?)));
    let files = files.filter(|(id, l)| !l.missing && !skipped.contains(id) && wanted.as_ref().is_none_or(|w| w.contains(id)));
    files
        .filter_map(|(id, l)| {
            let blob = l.blob.as_ref()?;
            let here = books.rows.get(id).and_then(|r| r.blob.as_ref()).is_some_and(|b| b.hash == blob.hash);
            (!here).then_some(blob.size)
        })
        .fold(0, u64::saturating_add)
}

/// オンに戻すのに、ディスクに要る大きさ。そのフォルダの分がなければ 0。
/// あれば、まだ届いていないほかの分も、同じディスクに来るので足し、[`RESERVE`] を残す。`others` は、ほかのまとまり
pub fn need(books: &Books, id: &str, others: &[Books]) -> u64 {
    let mut off = books.off.clone();
    off.remove(id);
    let inside = inside(books);
    if missing(books, &inside, &off, Some(id)) == 0 {
        return 0;
    }
    let rest = others.iter().map(|b| missing(b, &self::inside(b), &b.off, None));
    rest.fold(missing(books, &inside, &off, None), u64::saturating_add).saturating_add(RESERVE)
}

/// 空きの判定。`free` は、調べられなければ None
pub fn room(need: u64, free: Option<u64>) -> Result<(), Refused> {
    match free {
        _ if need == 0 => Ok(()),
        None => Err(Refused::SpaceUnknown),
        Some(free) if free < need => Err(Refused::NoSpace { need, free }),
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests;

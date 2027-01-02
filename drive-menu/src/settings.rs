//! 設定画面に何を出すか。行、字下げ、文言、押せるか、理由、開け閉め、待ち中を決める。
//! OS にも時計にも触らない。`mac` は [`Panel::lines`] を写すだけ。決まりは docs/eisdrive.md の「設定画面」。
//!
//! フォルダの名前は、ログにも標準出力にも出さない（`Debug` にも出さない）。

use crate::Reason;
use crate::view::{odd, size};
use eisdrive::Id;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

pub const WINDOW_TITLE: &str = "Eisdrive の設定";
const TITLE: &str = "この Mac に置くフォルダ";
const DESCRIPTION: &str = "オフにすると、この Mac から消えて、サーバーにだけ残ります。\nほかの端末は変わりません。";

/// 字下げする段の上限。深いフォルダが、画面の外へ出ないように
const DEEPEST: usize = 10;

/// まとまり
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Group {
    /// 自分だけ
    Own,
    /// 家族
    Family,
}

impl Group {
    fn heading(self) -> &'static str {
        match self {
            Group::Own => "自分だけ",
            Group::Family => "家族",
        }
    }
}

/// フォルダの、記録の上の様子
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    On,
    /// 外し終わった
    Off,
    /// 外している途中
    Removing,
    /// 上のフォルダがオフ。切り替えられない
    UpperOff,
}

impl State {
    /// 自分でオフにした
    fn turned_off(self) -> bool {
        matches!(self, State::Off | State::Removing)
    }
}

/// 一覧の1件
#[derive(Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: Id,
    pub parent: Option<Id>,
    pub name: String,
    pub state: State,
    pub size: u64,
}

impl fmt::Debug for Folder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Folder { id, parent, name: _, state, size } = self;
        f.debug_struct("Folder").field("id", id).field("parent", parent).field("state", state).field("size", size).finish()
    }
}

/// 一覧を渡せない理由
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Closed {
    Paused,
    Stopped(Reason),
    NotReady,
    Records,
}

impl Closed {
    fn text(self) -> String {
        match self {
            Closed::Paused => "一時停止中は変えられません。再開すると選べます。".into(),
            Closed::Stopped(reason) => format!("いまは選べません。{}。", reason.text()),
            Closed::NotReady => "サーバーにつながると選べます。".into(),
            Closed::Records => "この Mac の記録を読み書きできないので、選べません。".into(),
        }
    }
}

/// まとまり1つの一覧。中のものは、入っているフォルダのすぐ後ろに続く
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Area {
    pub group: Group,
    pub folders: Result<Vec<Folder>, Closed>,
}

/// 切り替えられなかった理由
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    NotReady,
    Gone,
    UpperOff,
    NoSpace { need: u64, free: u64 },
    SpaceUnknown,
    Records,
    NotRunning,
}

impl Refused {
    fn text(self) -> String {
        match self {
            Refused::NotReady => "サーバーにつながると選べます".into(),
            Refused::Gone => "このフォルダは、もうありません".into(),
            Refused::UpperOff => "上のフォルダがオフなので、切り替えられません".into(),
            Refused::NoSpace { need, free } => format!("空きが足りません（要る大きさ {}、空き {}）", size(need), size(free)),
            Refused::SpaceUnknown => "ディスクの空きを調べられないので、オンにできません".into(),
            Refused::Records => "この Mac の記録を読み書きできません".into(),
            Refused::NotRunning => "いまは同期が動いていないので、変えられません".into(),
        }
    }
}

/// フォルダの行を見分けるもの
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Key {
    pub group: Group,
    pub id: Id,
}

/// 文字だけの行の見た目
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Title,
    /// 2行に折り返す
    Description,
    Heading,
    /// フォルダの代わりの一言
    Message,
}

/// 画面で本人がしたこと
pub enum Press {
    /// スイッチを、この向きにした
    Switch(Key, bool),
    /// ▸ を、開く（true）か閉じる向きにした
    Expand(Key, bool),
}

/// フォルダの行
#[derive(Clone, PartialEq, Eq)]
pub struct Row {
    pub key: Key,
    /// 字下げの段
    pub depth: usize,
    /// 制御文字は置き換えてある
    pub name: String,
    /// スイッチの向き
    pub on: bool,
    /// スイッチを押せるか
    pub enabled: bool,
    /// 中にフォルダがあれば、開いているか
    pub open: Option<bool>,
    /// 名前の下の行
    pub detail: String,
    /// 閉じていて、中にオフがあるときの一言
    pub hint: Option<&'static str>,
    /// 切り替えられなかった理由
    pub error: Option<String>,
}

impl Row {
    /// ▸ の読み上げの名前。▸ がなければ None。スイッチの読み上げの名前は、`name` のまま
    pub fn disclosure_label(&self) -> Option<String> {
        let act = if self.open? { "閉じる" } else { "開く" };
        Some(format!("{}の中を{act}", self.name))
    }
}

impl fmt::Debug for Row {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Row { key, depth, name: _, on, enabled, open, detail, hint, error } = self;
        f.debug_struct("Row")
            .field("key", key)
            .field("depth", depth)
            .field("on", on)
            .field("enabled", enabled)
            .field("open", open)
            .field("detail", detail)
            .field("hint", hint)
            .field("error", error)
            .finish()
    }
}

/// 画面の上から順の1つ
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Line {
    Text { style: Style, text: String },
    Folder(Row),
}

/// 名前の下に並ぶ行の高さ
pub const SUB_HEIGHT: u32 = 17;

impl Line {
    /// 高さ（点）
    pub fn height(&self) -> u32 {
        match self {
            Line::Text { style: Style::Title, .. } => 26,
            Line::Text { style: Style::Description, .. } => 40,
            Line::Text { style: Style::Heading, .. } => 30,
            Line::Text { style: Style::Message, .. } => 40,
            Line::Folder(row) => {
                let more = u32::from(row.hint.is_some()) + u32::from(row.error.is_some());
                44 + more * SUB_HEIGHT
            }
        }
    }
}

/// 切り替えの頼み
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Request {
    pub key: Key,
    pub on: bool,
}

/// 開いている画面の中身
#[derive(Default)]
struct Open {
    /// まだ届いていなければ None
    listing: Option<Vec<Area>>,
    /// 開いた行。一覧が届き直しても、そのまま
    expanded: BTreeSet<Key>,
    /// 頼んで、結果を待っている向き
    pending: BTreeMap<Key, bool>,
    errors: BTreeMap<Key, Refused>,
}

impl Open {
    fn states(&self) -> HashMap<Key, State> {
        let areas = self.listing.iter().flatten();
        areas
            .filter_map(|area| Some((area.group, area.folders.as_ref().ok()?)))
            .flat_map(|(group, folders)| folders.iter().map(move |f| (Key { group, id: f.id.clone() }, f.state)))
            .collect()
    }

    fn folder_mut(&mut self, key: &Key) -> Option<&mut Folder> {
        let area = self.listing.iter_mut().flatten().find(|a| a.group == key.group)?;
        area.folders.as_mut().ok()?.iter_mut().find(|f| f.id == key.id)
    }

    fn rows(&self, group: Group, folders: &[Folder], out: &mut Vec<Line>) {
        let parents: HashSet<&str> = folders.iter().filter_map(|f| f.parent.as_deref()).collect();
        // 中にオフがあるもの。中のものが後ろに来るので、後ろから見る
        let mut holds_off: HashSet<&str> = HashSet::new();
        for f in folders.iter().rev() {
            if let Some(parent) = f.parent.as_deref()
                && (f.state.turned_off() || holds_off.contains(f.id.as_str()))
            {
                holds_off.insert(parent);
            }
        }
        // 見えている行の、字下げの段
        let mut depths: HashMap<&str, usize> = HashMap::new();
        // 下がオフになるもの（画面の向きで決める）
        let mut covering: HashSet<&str> = HashSet::new();
        for f in folders {
            let key = Key { group, id: f.id.clone() };
            let pending = self.pending.get(&key).copied();
            let upper = f.state == State::UpperOff || f.parent.as_deref().is_some_and(|p| covering.contains(p));
            let on = !upper && pending.unwrap_or(f.state == State::On);
            if !on {
                covering.insert(&f.id);
            }
            let depth = match f.parent.as_deref() {
                None => 0,
                Some(parent) => {
                    let Some(&above) = depths.get(parent) else { continue };
                    if !self.expanded.contains(&Key { group, id: parent.into() }) {
                        continue;
                    }
                    above + 1
                }
            };
            depths.insert(&f.id, depth);

            let open = parents.contains(f.id.as_str()).then(|| self.expanded.contains(&key));
            let size = size(f.size);
            let detail = match f.state {
                _ if upper => "上のフォルダがオフです".into(),
                _ if pending.is_some() => format!("{size} ・ 切り替えています"),
                State::Off => format!("{size} ・ サーバーにだけあります"),
                State::Removing => format!("{size} ・ この Mac から外しています"),
                State::On | State::UpperOff => size,
            };
            let hint = (open == Some(false) && on && holds_off.contains(f.id.as_str())).then_some("中にオフのフォルダがあります");
            out.push(Line::Folder(Row {
                depth: depth.min(DEEPEST),
                name: f.name.chars().map(|c| if odd(c) { '\u{fffd}' } else { c }).collect(),
                on,
                enabled: !upper && pending.is_none(),
                open,
                detail,
                hint,
                error: self.errors.get(&key).map(|e| e.text()),
                key,
            }));
        }
    }

    fn lines(&self, stopped: bool) -> Vec<Line> {
        let text = |style, text: &str| Line::Text { style, text: text.into() };
        let mut out = vec![text(Style::Title, TITLE), text(Style::Description, DESCRIPTION)];
        if stopped {
            out.push(text(Style::Message, &Closed::Stopped(Reason::Error).text()));
            return out;
        }
        let Some(listing) = &self.listing else {
            out.push(text(Style::Message, "フォルダを読み込んでいます。"));
            return out;
        };
        // どのまとまりも同じ理由なら、一言だけ
        if let Some(Err(first)) = listing.first().map(|a| &a.folders)
            && listing.iter().all(|a| a.folders.as_ref().err() == Some(first))
        {
            out.push(text(Style::Message, &first.text()));
            return out;
        }
        if listing.iter().all(|a| a.folders.as_ref().is_ok_and(Vec::is_empty)) {
            out.push(text(Style::Message, "フォルダはまだありません。そろえるフォルダの中にフォルダを作ると、ここで選べます。"));
            return out;
        }
        for area in listing {
            out.push(text(Style::Heading, area.group.heading()));
            match &area.folders {
                Err(why) => out.push(text(Style::Message, &why.text())),
                Ok(folders) if folders.is_empty() => out.push(text(Style::Message, "フォルダはありません。")),
                Ok(folders) => self.rows(area.group, folders, &mut out),
            }
        }
        out
    }
}

/// 設定画面。閉じている間は、何も持たない
#[derive(Default)]
pub struct Panel {
    open: Option<Open>,
    /// 同期が止まって、もう一覧も結果も届かない
    stopped: bool,
}

impl Panel {
    /// 画面を開いた。開いていれば、そのまま
    pub fn show(&mut self) {
        self.open.get_or_insert_default();
    }
    /// 画面を閉じた。一覧も、開いた行も、理由も捨てる
    pub fn hide(&mut self) {
        self.open = None;
    }
    pub fn is_shown(&self) -> bool {
        self.open.is_some()
    }
    /// 同期のスレッドが終わった
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    /// 一覧が届いた
    pub fn folders(&mut self, listing: Vec<Area>) {
        let Some(open) = &mut self.open else { return };
        let before = open.states();
        open.listing = Some(listing);
        let now = open.states();
        // 様子が替わった行と、なくなった行の理由は、古い
        open.errors.retain(|key, _| now.get(key).is_some_and(|state| before.get(key) == Some(state)));
    }

    /// 頼みの結果が届いた。できたら、次の一覧が届くまで、頼んだ向きを見せる
    pub fn switched(&mut self, key: Key, on: bool, result: Result<(), Refused>) {
        let Some(open) = &mut self.open else { return };
        // この画面で頼んだものだけ
        if open.pending.remove(&key).is_none() {
            return;
        }
        match result {
            Ok(()) => {
                if let Some(folder) = open.folder_mut(&key) {
                    folder.state = if on { State::On } else { State::Removing };
                }
            }
            Err(why) => {
                open.errors.insert(key, why);
            }
        }
    }

    /// まとめて取り込んだ、本人がしたこと。頼むものを返す。押した順は分からないので、スイッチを ▸ より先にする
    /// （親を先に閉じると、子の行が見えなくなって、子の押し方を断る）
    pub fn take(&mut self, presses: Vec<Press>) -> Vec<Request> {
        let (switches, expands): (Vec<_>, Vec<_>) = presses.into_iter().partition(|p| matches!(p, Press::Switch(..)));
        let mut requests = Vec::new();
        for press in switches.into_iter().chain(expands) {
            match press {
                Press::Switch(key, on) => requests.extend(self.press(&key, on)),
                Press::Expand(key, open) => self.expand(&key, open),
            }
        }
        requests
    }

    /// 本人がスイッチを `on` の向きにした。頼むものがあれば返す
    pub fn press(&mut self, key: &Key, on: bool) -> Option<Request> {
        let pressable = self.lines().iter().any(|line| matches!(line, Line::Folder(r) if r.key == *key && r.enabled && r.on != on));
        let open = self.open.as_mut().filter(|_| pressable)?;
        open.errors.remove(key);
        open.pending.insert(key.clone(), on);
        Some(Request { key: key.clone(), on })
    }

    /// 本人が ▸ を押した
    pub fn expand(&mut self, key: &Key, expanded: bool) {
        let Some(open) = &mut self.open else { return };
        if expanded {
            open.expanded.insert(key.clone());
        } else {
            open.expanded.remove(key);
        }
    }

    /// 画面の上から順。閉じていれば、空
    pub fn lines(&self) -> Vec<Line> {
        self.open.as_ref().map_or_else(Vec::new, |open| open.lines(self.stopped))
    }
}

//! 3つの姿を比べて、することを決める。
//!
//! 1つの件には、1回に1つのことだけをする。残りは、次に見たときに決まる。

use crate::gate::{Answer, Gate, Limits, Subject, Topic};
use crate::name::{conflict, ignored, key, normal, numbered, unnumbered};
use crate::node::{Kind, Node, Order, hex, next_past, order};
use crate::off::{Off, Outside};
use crate::seen::{Here, Look, Seen, find, too_close};
use crate::state::{Blob, Live, Row, Rows, Scan, Server, Sort, Spot, Stat, There};
use crate::tree::{LOST, LOST_NAME, Place, Tree, Why, resolve_outside};
use crate::{Hash, Id};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Debug)]
pub struct Settings {
    pub place: Place,
    pub limits: Limits,
    /// この端末の時刻と UTC の差（ミリ秒）。両方を残すときの名前は、この端末の日時で付ける
    pub offset: i64,
    /// 件の数の上限（フォルダも数える）。「自分だけ」には付けない
    pub most: Option<usize>,
    /// これより大きいファイルは、続けて送らず、間を空ける
    pub large: u64,
    pub large_wait: i64,
}

/// 中身をどこから出すか
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Body {
    /// フォルダなど、中身がないか、変えない
    Keep,
    /// 同じまとまりに、もう預けてある。送らない
    Reuse(String),
    /// フォルダの、この番号のものを送る
    Send(usize),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Act {
    /// 中身を読んで、ハッシュを出す
    Read { entry: usize },
    /// 件を書く。`ver` は、比べたときの版（なければ、件がないか、消えている）。違っていたら書かず、もう一度決める。
    /// 控えを先に `row` にしてから書く（送ったら、ファイルの ID を入れる）。間で落ちると、次に、届いていない分として書き直す。
    /// 逆の順だと、自分が書いたものを、ほかの端末のものと取り違える
    Put { id: Id, node: Node, body: Body, ver: Option<String>, row: Option<Box<Row>> },
    /// 件を消す。`ver` が違っていたら、消さない。書けたら、控えの行を消す
    /// `mark` は、この削除の番号に使う（サーバーの消した印の `ver` になる）
    Delete { id: Id, ver: String, mark: String },
    /// 「消してよい」の答えの件を足す。同じ一覧の `Delete` より先に送信待ちへ入れる。断られたら捨てる（ほかの端末が聞くだけ）
    Agree { id: Id, data: String },
    /// フォルダに置く。置いたら、控えを `row` にする（`stat` と `seen` は、置いたものに合わせる）
    Make { id: Id, row: Box<Row> },
    /// 中身を入れ替える。`old` と違っていたら、しない。
    /// 開いたままのアプリが書くと、時刻が変わらないことがあるので、直前に中身も読んで比べる。
    /// 違っていたら、読んだハッシュを次の一覧に入れる
    Replace { id: Id, entry: usize, old: Before, row: Box<Row> },
    /// フォルダの中で、名前か場所を変える。互いの場所へ動くものがあるので、まとめてする
    Move { id: Id, entry: usize, row: Box<Row> },
    /// 実行できる印だけを変える
    Mode { id: Id, entry: usize, row: Box<Row> },
    /// 両方で直した。フォルダのほうの名前を変える。控えの行は、変える前に消す（次から、新しいファイルになる。
    /// 行が残ったまま落ちると、本人が名前を変えたように見える）
    Aside { id: Option<Id>, entry: usize, name: String },
    /// ゴミ箱へ移す。`all` の行を消す。中のものが `old` と1つでも違うか、増えていたら、しない（比べ方は `Replace` と同じ）
    Trash { id: Id, entry: usize, old: Vec<(usize, Before)>, all: Vec<Id> },
    /// 控えだけを直す
    Know { id: Id, row: Box<Row> },
    /// 控えの行を消す。フォルダには触らない
    Forget { id: Id },
    /// オフのフォルダのもの（サーバーに同じ中身があるもの）を、この端末から外す。ゴミ箱には移さない。
    /// `entry` の場所に、`old` のとおりのものがあるときだけ（比べ方は `Replace` と同じ）。消す直前に、もう一度確認する。
    /// **控えの行を先に消してから、消す。** 間で落ちても「控えがなく、ある」になるだけで、本人が消したようには見えない。
    /// フォルダは、空か、残るものが送らない名前のふつうのファイルだけのとき（そのファイルごと消す）。
    /// 送らない名前でもフォルダやリンクがあれば、残す。中のものの `Remove` が、先に並ぶ
    Remove { id: Id, entry: usize, old: Before },
}

/// 触る直前に、こうなっているはずの姿
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Before {
    pub stat: Stat,
    /// ファイルの中身。送らないものと、フォルダは None
    pub hash: Option<Hash>,
}

/// 本人に見せること。止まりはしない
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Note {
    /// 名前を文字として読めない、リンクなど、送れないもの
    NotSent(usize),
    /// 件の数の上限で、送れない
    Full(usize),
    /// 上限が近い
    Nearly,
    /// 道が長すぎて、置けない
    TooLong(Id),
    /// 場所に、送らないものがある
    Blocked(Id),
    /// サーバーに中身がなく、この端末にもない
    NoBody(Id),
    /// ほかの端末と直し合いになったので、やめた
    Fighting(Id),
    /// 入れるフォルダの件が読めないので、中のものを置けない
    Unreadable(Id),
    /// 番号が上限に来ていて、書くと、どの端末でも読めなくなる
    Spent(Id),
    /// サーバーの姿から、件が見えなくなった
    Vanished(Id),
}

#[derive(Default, Debug)]
pub struct Plan {
    pub acts: Vec<Act>,
    /// フォルダの一覧の順に、どの件か。置く先のフォルダを探すのに使う
    pub item: Vec<Option<Id>>,
    pub notes: BTreeSet<Note>,
    /// することは決まっているのに、いまは待っていて、`acts` にも `notes` にも出ないものがある。
    /// 時間（消す前の待ち、大きいファイルの間隔）か、ファイルを開いているアプリを待っている。本人に聞いている分は入れない
    pub waiting: bool,
    /// 外している途中（[`crate::off::Stage::Removing`]）のオフのフォルダのうち、手元に何も残っていないもの。
    /// 呼ぶ側が「外し終わった」に進める
    pub cleared: BTreeSet<Id>,
}

/// もう一方のまとまり（「自分だけ」と「家族」）で、まだサーバーに届いていないもの。
/// 移した先が届くまで、元を消さない
#[derive(Default, Debug)]
pub struct Moving {
    pub numbers: HashSet<u64>,
    pub contents: HashSet<Hash>,
}
impl Moving {
    pub fn of(rows: &Rows, scan: &Scan) -> Moving {
        Moving::from_seen(&find(rows, scan), rows, scan)
    }
    /// `seen` は、同じ `rows` と `scan` を [`find`] に渡したもの
    pub fn from_seen(seen: &Seen, rows: &Rows, scan: &Scan) -> Moving {
        let mut out = Moving::default();
        for (e, entry) in scan.iter().enumerate().filter(|(_, entry)| entry.sort == Sort::File) {
            if seen.item[e].is_none_or(|id| !rows[id].confirmed) {
                out.numbers.insert(entry.stat.ino);
                out.contents.extend(entry.hash);
            }
        }
        out.contents.extend(rows.values().filter(|r| !r.confirmed).filter_map(|r| Some(r.blob.as_ref()?.hash)));
        out
    }
}

pub struct Input<'a> {
    pub now: i64,
    pub settings: &'a Settings,
    pub rows: &'a Rows,
    pub scan: &'a Scan,
    /// 同期が最後まで終わったときの姿
    pub server: &'a Server,
    pub moving: &'a Moving,
    /// オフのフォルダ
    pub off: &'a Off,
}

struct Maker<'a, 'f> {
    i: &'a Input<'a>,
    seen: Seen<'a>,
    tree: Tree<'a>,
    gate: &'a mut Gate,
    fresh: &'f mut dyn FnMut() -> Id,
    acts: Vec<Act>,
    notes: BTreeSet<Note>,
    /// [`Plan::waiting`]
    waiting: bool,
    /// 一覧の順に、どの件か。この回で足す分も入れる
    item: Vec<Option<Id>>,
    /// 一覧の順に、中に入っているもの
    inside: HashMap<Option<usize>, Vec<usize>>,
    /// 預けてある中身。件の数だけ大きいので、使うときに作る
    stored: Option<HashMap<Hash, &'a str>>,
    /// フォルダとサーバーにある名前。使うときに作る
    used_here: HashMap<Option<usize>, HashSet<String>>,
    used_there: Option<HashMap<Option<Id>, HashSet<String>>>,
    /// この回で、名前が決まったもの（フォルダごと）
    taken: HashMap<Option<Id>, HashSet<String>>,
    /// フォルダにあるか、この回で置くフォルダ
    ready: HashSet<Id>,
    moves: Vec<(usize, Id, usize, Box<Row>)>,
    /// 行き先のフォルダがまだないので、動かせないもの
    stuck: HashMap<usize, (Id, Box<Row>)>,
    sends: Vec<(Subject, usize, Act)>,
    deletes: BTreeMap<Id, String>,
    trash: BTreeMap<Id, usize>,
    /// 消えたフォルダを、作り直す
    revive: BTreeSet<Id>,
    /// どれかの端末で「消してよい」と答えてある印
    agreed: HashSet<&'a str>,
    /// オフで外れるもの
    outside: Outside<'a>,
    /// 外してよいもの。一覧の順
    removable: BTreeMap<usize, Id>,
}

/// `fresh` は、新しい件の ID と、削除の番号を作る。どちらも、同期の部品と同じ、使い回さない乱数
pub fn plan(input: &Input, gate: &mut Gate, fresh: &mut dyn FnMut() -> Id) -> Plan {
    plan_seen(input, find(input.rows, input.scan), gate, fresh)
}

/// [`plan`] と同じ。`seen` は、`input` の `rows` と `scan` を [`find`] に渡したもの
pub fn plan_seen<'a>(input: &'a Input<'a>, seen: Seen<'a>, gate: &'a mut Gate, fresh: &mut dyn FnMut() -> Id) -> Plan {
    let known = |id: &Id| input.rows.get(id).is_some_and(|r| r.node.kind == Kind::Dir);
    let outside = Outside::of(input.server, input.rows, input.off);
    let tree = resolve_outside(input.server, known, input.settings.place, |id| outside.has(id));
    let mut inside: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for (e, entry) in input.scan.iter().enumerate() {
        inside.entry(entry.up).or_default().push(e);
    }
    let agreed = input.server.values().filter_map(|t| if let There::Consent(c, _) = t { Some(c) } else { None });
    let agreed = agreed.flat_map(|c| c.marks.iter().map(String::as_str)).collect();
    let item = seen.item.iter().map(|id| id.cloned()).collect();
    let mut m = Maker {
        i: input,
        seen,
        tree,
        gate,
        fresh,
        acts: Vec::new(),
        notes: BTreeSet::new(),
        waiting: false,
        item,
        inside,
        stored: None,
        used_here: HashMap::new(),
        used_there: None,
        taken: HashMap::new(),
        ready: HashSet::new(),
        moves: Vec::new(),
        stuck: HashMap::new(),
        sends: Vec::new(),
        deletes: BTreeMap::new(),
        trash: BTreeMap::new(),
        revive: BTreeSet::new(),
        agreed,
        outside,
        removable: BTreeMap::new(),
    };
    m.acts.extend(m.seen.read.iter().map(|&entry| Act::Read { entry }));
    m.revive = m.tree.revive.clone();
    m.fresh_entries();
    m.rows();
    m.gone_dirs();
    m.renames();
    m.revives();
    m.sends();
    m.moves();
    m.makes();
    m.deletes();
    m.trash();
    m.removes();
    m.answers();
    m.readable();
    let waiting = m.waiting || m.gate.holding.is_some();
    let cleared = m.cleared();
    Plan { acts: m.acts, item: m.item, notes: m.notes, waiting, cleared }
}

/// まだ控えにない件。キーは、入っているフォルダの件と、名前の [`key`]
#[derive(Default)]
struct Open<'a> {
    /// 置く場所。引き継いだ件は `None` にする（1件を2つに引き継がない）
    slots: HashMap<(Option<&'a str>, String), Cell<Option<&'a str>>>,
    /// 名前や親が決まるのを待っていて、置く場所がまだないもの。サーバーの名前で引く
    waiting: HashMap<(Option<&'a str>, String), Vec<&'a str>>,
    /// 「名前 (2)」の形のもの。元の名前で引く
    numbered: HashMap<(Option<&'a str>, String), Vec<&'a str>>,
    /// `slots` か `waiting` の件がある、フォルダの件
    folders: HashSet<Option<&'a str>>,
    taken: HashSet<&'a str>,
}
impl Open<'_> {
    fn is_empty(&self) -> bool {
        self.slots.is_empty() && self.waiting.is_empty()
    }
}

/// 引き継ぐときの、名前の近さ
#[derive(Clone, Copy)]
enum Near {
    /// 同じ字
    Name,
    /// 大文字小文字などの違いだけ
    Key,
    /// 重なって、「名前 (2)」にどけられた
    Numbered,
}

fn boxed(row: Row) -> Box<Row> {
    Box::new(row)
}

impl<'a> Maker<'a, '_> {
    fn live(&self, id: &str) -> Option<&'a Live> {
        self.i.server.get(id).and_then(There::as_live)
    }
    fn here(&self, id: &Id) -> Here {
        self.seen.of.get(id).copied().unwrap_or(Here::Hidden)
    }
    fn stat(&self, entry: usize) -> Stat {
        self.i.scan[entry].stat
    }
    fn before(&self, entry: usize) -> Before {
        let known = || self.i.rows.get(self.item[entry].as_ref()?)?.blob.as_ref().map(|b| b.hash);
        Before { stat: self.stat(entry), hash: self.i.scan[entry].hash.or_else(known) }
    }
    fn spot(&self, entry: usize, parent: Option<Id>) -> Spot {
        let e = &self.i.scan[entry];
        Spot { parent, name: e.name.clone().unwrap_or_default(), stat: e.stat, seen: self.i.now }
    }
    /// 入っているフォルダの件。まだ件になっていなければ None
    fn parent(&self, entry: usize) -> Option<Option<Id>> {
        match self.i.scan[entry].up {
            None => Some(None),
            Some(up) => self.item[up].clone().map(Some),
        }
    }
    /// `dir` の中に `entry` がある
    fn holds(&self, dir: usize, entry: usize) -> bool {
        std::iter::successors(self.i.scan[entry].up, |&e| self.i.scan[e].up).any(|e| e == dir)
    }
    fn path(&self, entry: usize) -> String {
        let mut names = Vec::new();
        let mut at = Some(entry);
        while let Some(e) = at {
            names.push(self.i.scan[e].name.as_deref().unwrap_or("?"));
            at = self.i.scan[e].up;
        }
        names.reverse();
        names.join("/")
    }
    /// 「中身が多く変わった」の答えが効く中身。答えたあとに変わったら、効かない
    fn content_mark(&self, entry: usize) -> Option<String> {
        self.before(entry).hash.map(|hash| hex(&hash))
    }
    /// 開いているか、中に開いているものがある。名前も場所も変えない
    fn held_open(&self, entry: usize) -> bool {
        self.i.scan[entry].locked || self.inside.get(&Some(entry)).into_iter().flatten().any(|&e| self.held_open(e))
    }
    /// 控えに書いてある道
    fn row_path(&self, id: &Id) -> String {
        let mut names = Vec::new();
        let mut at = Some(id);
        while let Some(row) = at.and_then(|id| self.i.rows.get(id)).filter(|_| names.len() < 200) {
            names.push(row.spot.name.as_str());
            at = row.spot.parent.as_ref();
        }
        names.reverse();
        names.join("/")
    }
    /// 同じフォルダにある名前と、これから置く名前
    fn is_taken(&mut self, entry: usize, name: &str) -> bool {
        let parent = self.parent(entry).flatten();
        let up = self.i.scan[entry].up;
        let (scan, inside, server) = (self.i.scan, &self.inside, self.i.server);
        let here = self
            .used_here
            .entry(up)
            .or_insert_with(|| inside.get(&up).into_iter().flatten().filter_map(|&e| scan[e].name.as_deref()).map(key).collect());
        let there = self.used_there.get_or_insert_with(|| {
            let mut out: HashMap<Option<Id>, HashSet<String>> = HashMap::new();
            for (id, want) in &self.tree.want {
                if let Some(live) = server.get(*id).and_then(There::as_live) {
                    out.entry(want.parent.map(Into::into)).or_default().insert(key(&live.node.name));
                }
            }
            out
        });
        here.contains(name)
            || there.get(&parent).is_some_and(|t| t.contains(name))
            || self.taken.get(&parent).is_some_and(|t| t.contains(name))
    }
    fn aside(&mut self, id: Option<Id>, entry: usize) {
        if self.i.scan[entry].locked {
            self.waiting = true;
            return;
        }
        let s = self.i.settings;
        let name = normal(self.i.scan[entry].name.as_deref().unwrap_or_default());
        let mut used = HashSet::new();
        let new = loop {
            let new = conflict(&name, self.i.now + s.offset, |k| used.contains(k));
            let k = key(&new);
            if !self.is_taken(entry, &k) {
                break new;
            }
            used.insert(k);
        };
        let parent = self.parent(entry).flatten();
        self.taken.entry(parent).or_default().insert(key(&new));
        self.acts.push(Act::Aside { id, entry, name: new });
    }

    /// 控えにないもの
    fn fresh_entries(&mut self) {
        let mut open = Open::default();
        for (id, want) in &self.tree.want {
            // 親が決まらない件は、どのフォルダのものか分からないので、つながない
            // 外し終わったフォルダのものにも、つながない。同じ場所にできたものは、新しい件
            if self.i.rows.contains_key(*id) || matches!(want.not, Some(Why::Ignored | Why::Orphan)) || self.outside.done(id) {
                continue;
            }
            let live = self.live(id).expect("want にあるのは、生きている件だけ");
            if let Some(name) = unnumbered(&live.node.name) {
                open.numbered.entry((want.parent, key(&name))).or_default().push(id);
            }
            open.folders.insert(want.parent);
            if want.not == Some(Why::Wait) {
                open.waiting.entry((want.parent, key(&live.node.name))).or_default().push(id);
            } else {
                open.slots.insert((want.parent, key(&want.name)), Cell::new(Some(*id)));
            }
        }
        // 引き継ぎを済ませた、フォルダの中
        let mut adopted: HashSet<Option<usize>> = HashSet::new();
        let mut count = self.i.server.values().filter(|t| !matches!(t, There::Gone(_) | There::Consent(..))).count();
        let most = self.i.settings.most.unwrap_or(usize::MAX);
        if count >= most / 10 * 9 {
            self.notes.insert(Note::Nearly);
        }
        for e in 0..self.i.scan.len() {
            let up = self.i.scan[e].up;
            // 親が先に並ぶので、ここでは、親の件は決まっている
            if !open.is_empty() && adopted.insert(up) {
                self.adopt(up, &mut open);
            }
            let entry = &self.i.scan[e];
            if self.item[e].is_some() {
                continue;
            }
            let Some(name) = entry.name.as_deref().filter(|_| matches!(entry.sort, Sort::File | Sort::Dir)) else {
                self.notes.insert(Note::NotSent(e));
                continue;
            };
            if ignored(name) {
                continue;
            }
            let Some(parent) = self.parent(e) else { continue };
            // 形の分からないフォルダの中には、足さない
            if parent.as_ref().is_some_and(|p| matches!(self.i.server.get(p), Some(There::Strange))) {
                continue;
            }
            let kind = if entry.sort == Sort::Dir { Kind::Dir } else { Kind::File };
            let hash = entry.hash.filter(|_| entry.calm);
            // 同じ名前の件があるのに、中身が違う
            let slot = (!open.slots.is_empty()).then(|| open.slots.get(&(parent.as_deref(), key(name)))).flatten();
            if kind == Kind::File && slot.and_then(Cell::get).is_some_and(|id| self.live(id).is_some_and(|l| l.blob.is_some())) {
                if hash.is_some() {
                    self.aside(None, e);
                }
                continue;
            }
            if kind == Kind::File && hash.is_none() {
                continue;
            }
            if count >= most {
                self.notes.insert(Note::Full(e));
                continue;
            }
            count += 1;
            let node = Node {
                kind,
                name: normal(name),
                parent: parent.clone(),
                place: 1,
                content: if kind == Kind::File { 1 } else { 0 },
                past: Vec::new(),
                made: self.i.now,
                mtime: if kind == Kind::File { entry.stat.mtime } else { 0 },
                exec: kind == Kind::File && entry.exec.unwrap_or(false),
            };
            let id = (self.fresh)();
            let (body, blob) = self.body(e, hash);
            let row = Row {
                node: node.clone(),
                blob,
                spot: self.spot(e, parent.clone()),
                mine: true,
                again: false,
                confirmed: false,
                sent_at: self.i.now,
                fixes: (0, 0),
            };
            self.item[e] = Some(id.clone());
            // 消えたフォルダに足したなら、フォルダを作り直す
            if let Some(p) = parent.filter(|p| matches!(self.i.server.get(p), Some(There::Gone(_)))) {
                self.revive.insert(p);
            }
            self.acts.push(Act::Put { id, node, body, ver: None, row: Some(boxed(row)) });
        }
    }
    /// `up` の中の控えにないものを、まだ置いていない、中身が同じ件につなぐ。名前の近いものから順に、全部を見る
    /// （1つずつ見ると、大文字小文字だけ違う2つが、相手の件と取り違える）
    fn adopt(&mut self, up: Option<usize>, open: &mut Open<'a>) {
        let parent = match up {
            None => None,
            Some(up) => match &self.item[up] {
                Some(id) => Some(id.clone()),
                None => return,
            },
        };
        if !open.folders.contains(&parent.as_deref()) {
            return;
        }
        // 一覧の並び順で、答えが変わらないように、名前の順に見る
        let mut entries = self.inside.get(&up).cloned().unwrap_or_default();
        entries.sort_by(|&a, &b| self.i.scan[a].name.cmp(&self.i.scan[b].name));
        // まだつないでいないファイルの名前。ハッシュを読んでいないもの、中身が違うものの名前の件は、ゆるい名前で取らない
        let mut mine: HashSet<String> = HashSet::new();
        for near in [Near::Name, Near::Key, Near::Numbered] {
            // 前の段でつないだものを除くので、段ごとに作り直す
            if !matches!(near, Near::Name) {
                let left = entries.iter().filter(|&&e| self.item[e].is_none());
                mine = left.filter_map(|&e| self.i.scan[e].name.as_deref().map(normal)).collect();
            }
            for &e in &entries {
                let entry = &self.i.scan[e];
                let dir = entry.sort == Sort::Dir;
                let hash = entry.hash.filter(|_| entry.calm);
                if self.item[e].is_some() || !(dir || entry.sort == Sort::File && hash.is_some()) {
                    continue;
                }
                let Some(name) = entry.name.as_deref().filter(|name| !ignored(name)) else { continue };
                let at = (parent.as_deref(), key(name));
                let slot = open.slots.get(&at).and_then(Cell::get);
                let same_key = slot.into_iter().chain(open.waiting.get(&at).into_iter().flatten().copied());
                let mut candidates: Vec<&'a str> = match near {
                    Near::Name => {
                        let name = normal(name);
                        same_key
                            .filter(|id| {
                                let want = &self.tree.want[id].name;
                                normal(want) == name || self.live(id).is_some_and(|l| l.node.name == name)
                            })
                            .collect()
                    }
                    Near::Key => same_key.collect(),
                    // 「名前 (2)」は、元の名前の件がほかにあるときだけ。なければ、本人が変えた名前かもしれない
                    Near::Numbered if open.slots.contains_key(&at) || open.waiting.contains_key(&at) => {
                        open.numbered.get(&at).cloned().unwrap_or_default()
                    }
                    Near::Numbered => Vec::new(),
                };
                // 2つ以上あれば、古いものから
                candidates.sort_by_key(|id| (self.live(id).map(|l| l.node.made), *id));
                let found = candidates.into_iter().filter(|id| !open.taken.contains(id)).find(|id| {
                    // ほかのファイルと同じ字の名前の件は、そのファイルに残す
                    let others = |other: &str| other != normal(name) && mine.contains(other);
                    let kept = !matches!(near, Near::Name)
                        && (others(&normal(&self.tree.want[id].name)) || self.live(id).is_some_and(|l| others(&l.node.name)));
                    !kept
                        && self.live(id).is_some_and(|l| match &l.blob {
                            None => dir && l.node.kind == Kind::Dir,
                            Some(blob) => !dir && hash == Some(blob.hash),
                        })
                });
                let Some(id) = found else { continue };
                open.taken.insert(id);
                let want = &self.tree.want[id];
                if let Some(slot) = open.slots.get(&(want.parent, key(&want.name))).filter(|s| s.get() == Some(id)) {
                    slot.set(None);
                }
                let live = self.live(id).expect("want にあるのは、生きている件だけ");
                // 控えをなくす前に、自分が直したものかもしれない
                let row = Row { spot: self.spot(e, parent.clone()), mine: true, ..placed(live) };
                self.item[e] = Some(id.into());
                self.acts.push(Act::Know { id: id.into(), row: boxed(row) });
            }
        }
    }
    fn body(&mut self, entry: usize, hash: Option<Hash>) -> (Body, Option<Blob>) {
        let Some(hash) = hash else { return (Body::Keep, None) };
        let size = self.stat(entry).size;
        let server = self.i.server;
        let stored = self.stored.get_or_insert_with(|| {
            let mut stored = HashMap::new();
            for live in server.values().filter_map(There::as_live).filter(|l| !l.missing) {
                if let Some(blob) = live.blob.as_ref().filter(|b| !b.file.is_empty()) {
                    stored.entry(blob.hash).or_insert(blob.file.as_str());
                }
            }
            stored
        });
        match stored.get(&hash) {
            Some(file) => (Body::Reuse(file.to_string()), Some(Blob { file: file.to_string(), hash, size })),
            None => (Body::Send(entry), Some(Blob { file: String::new(), hash, size })),
        }
    }

    /// 控えにあるもの
    fn rows(&mut self) {
        for (id, row) in self.i.rows {
            let here = self.here(id);
            if matches!(here, Here::At { .. }) && row.node.kind == Kind::Dir {
                self.ready.insert(id.clone());
            }
            let outside = self.outside.has(id);
            // 見えないものは、外さずに待つ
            self.waiting |= outside && matches!(here, Here::Hidden | Here::At { look: Look::Wait, .. });
            match (self.i.server.get(id), here) {
                // 分からない間は外せない。手元に残るうちは、そろっていない
                (Some(There::Strange | There::Consent(..)), Here::At { .. }) => self.waiting |= outside,
                (Some(There::Strange | There::Consent(..)), _) | (_, Here::Hidden) => {}
                (_, Here::At { look: Look::Wait, .. }) => {}
                (None, Here::At { entry, .. }) if !row.confirmed => self.put_again(id, row, entry),
                (None, Here::Absent) if !row.confirmed => self.acts.push(Act::Forget { id: id.clone() }),
                (None, _) => drop(self.notes.insert(Note::Vanished(id.clone()))),
                (Some(There::Gone(_)), Here::Absent) => {
                    if !self.tree.revive.contains(id) {
                        self.acts.push(Act::Forget { id: id.clone() });
                    }
                }
                (Some(There::Gone(mark)), Here::At { entry, moved, look }) => {
                    // 答えがあっても、この端末で直したものは残す
                    let kept = moved || look == Look::Changed || self.exec_changed(row, entry) || !row.confirmed;
                    if row.node.kind == Kind::File && (kept || self.gate.restores(Topic::DeletedThere, id, mark)) {
                        self.put_again(id, row, entry);
                    } else if row.node.kind == Kind::File {
                        self.trash.insert(id.clone(), entry);
                    } else if kept || self.gate.restores(Topic::DeletedThere, id, mark) {
                        self.revive.insert(id.clone());
                    }
                }
                // 外す途中で落ちたのか、本人が消した直後にオフにしたのかは、分からない。サーバーには残す
                (Some(There::Live(_)), Here::Absent) if outside => self.acts.push(Act::Forget { id: id.clone() }),
                (Some(There::Live(live)), Here::Absent) => self.absent(id, row, live),
                (Some(There::Live(live)), Here::At { entry, moved, look }) => {
                    if outside && self.same_as_server(id, row, live, entry, moved, look) {
                        self.removable.insert(entry, id.clone());
                    } else {
                        // 送る、替えるが済んでから外す
                        self.waiting |= outside;
                        self.both(id, row, live, entry, moved, look);
                    }
                }
            }
        }
    }
    fn exec_changed(&self, row: &Row, entry: usize) -> bool {
        row.node.kind == Kind::File && self.i.scan[entry].exec.is_some_and(|x| x != row.node.exec)
    }
    /// 手元のものを消しても、何も失わない：サーバーに同じ中身があり、この端末から送るものがない
    fn same_as_server(&self, id: &Id, row: &Row, live: &Live, entry: usize, moved: bool, look: Look) -> bool {
        let read = self.i.scan[entry].hash;
        let content = match (&row.blob, &live.blob) {
            (Some(mine), Some(other)) => mine.hash == other.hash && read.is_none_or(|h| h == mine.hash),
            (mine, other) => mine.is_none() && other.is_none(),
        };
        // 印だけを古いほうに戻されたものは、先に直す
        let exec = !self.exec_changed(row, entry) && (live.node.exec == row.node.exec || live.node.content >= row.node.content);
        // 場所は、サーバーのほうが進んでいれば、そちらが勝つ。そうでなければ、動かした分も、戻された分もないこと
        let place = Self::ahead(row, live).1
            || (&live.node.parent, &live.node.name) == (&row.node.parent, &row.node.name)
                && self.moved_to(row, entry).is_some_and(|to| !moved || (&to.0, &to.1) == (&row.node.parent, &row.node.name));
        !live.pending && !live.missing && row.confirmed && look == Look::Same && content && exec && place && !self.seen.emptied.contains(id)
    }
    /// サーバーのほうが、控えの知らない姿になっている
    fn ahead(row: &Row, live: &Live) -> (bool, bool) {
        let content = match (row.turn(), live.turn()) {
            (Some(mine), Some(other)) => match order(mine, other) {
                Order::Same => live.node.exec != row.node.exec && live.node.content >= row.node.content,
                Order::Newer | Order::Apart => true,
                Order::Older => false,
                Order::Unknown => live.node.content >= row.node.content || !row.confirmed,
            },
            _ => false,
        };
        let (p, q) = (&row.node, &live.node);
        let place = q.place > p.place || q.place == p.place && (&q.parent, &q.name) != (&p.parent, &p.name);
        (content, place)
    }
    fn absent(&mut self, id: &Id, row: &Row, live: &Live) {
        let (content, place) = Self::ahead(row, live);
        // 消していないほうを残す。行を消すと、次に置く
        if content || place || live.missing || self.gate.restores(Topic::DeletedHere, id, &Some(live.ver.clone())) {
            self.acts.push(Act::Forget { id: id.clone() });
        } else {
            self.deletes.insert(id.clone(), live.ver.clone());
        }
    }
    /// いまフォルダにある場所を、件の形に
    fn moved_to(&self, row: &Row, entry: usize) -> Option<(Option<Id>, String)> {
        let parent = self.parent(entry)?;
        let name = normal(self.i.scan[entry].name.as_deref()?);
        // 動かしていないほうは、サーバーの本当の親と名前のまま（ディスクでの名前とは、違うことがある）
        Some((
            if parent == row.spot.parent { row.node.parent.clone() } else { parent },
            if name == normal(&row.spot.name) { row.node.name.clone() } else { name },
        ))
    }
    /// サーバーにないか、消えている件を、フォルダの姿で書き直す
    fn put_again(&mut self, id: &Id, row: &Row, entry: usize) {
        let Some((parent, name)) = self.moved_to(row, entry) else { return };
        let mut node = row.node.clone();
        if (&parent, &name) != (&node.parent, &node.name) {
            (node.parent, node.name, node.place) = (parent, name, node.place + 1);
        }
        let hash = row.blob.as_ref().map(|b| self.i.scan[entry].hash.unwrap_or(b.hash));
        let mut seen = row.clone();
        if hash != row.blob.as_ref().map(|b| b.hash) || self.exec_changed(row, entry) {
            self.edit(&mut node, row, entry, row.node.content);
            seen.again = if hash != row.blob.as_ref().map(|b| b.hash) { row.mine } else { row.again };
            (seen.mine, seen.sent_at) = (true, self.i.now);
        }
        let (body, blob) = self.body(entry, hash);
        (seen.node, seen.blob, seen.confirmed) = (node.clone(), blob, false);
        seen.spot = self.spot(entry, self.parent(entry).flatten());
        self.acts.push(Act::Put { id: id.clone(), node, body, ver: None, row: Some(boxed(seen)) });
    }
    fn edit(&self, node: &mut Node, row: &Row, entry: usize, most: i64) {
        let e = &self.i.scan[entry];
        if let Some(turn) = row.turn().filter(|t| e.hash.is_some_and(|h| h != *t.hash)) {
            node.past = next_past(turn, row.mine && row.again);
            node.mtime = e.stat.mtime;
        }
        node.content = most.max(row.node.content) + 1;
        node.exec = e.exec.unwrap_or(row.node.exec);
    }

    /// 3つとも同じで、[`Self::both`] が何もせずに終わる件。写しを作らずに分かる分だけを見る。
    /// 当てはまらないときは、何も決めない。
    /// `both` に「変わっていなくてもすること」を足すときは、ここも直す（直さないと、その件には届かない）
    fn unchanged(&self, id: &Id, row: &Row, live: &Live, entry: usize, moved: bool, look: Look) -> bool {
        let e = &self.i.scan[entry];
        let parent = match e.up {
            None => row.spot.parent.is_none(),
            Some(up) => self.item[up].is_some() && self.item[up] == row.spot.parent,
        };
        let Some(name) = e.name.as_deref() else { return false };
        // 場所と中身
        parent
            && !moved
            && !(row.blob.is_some() && look == Look::Changed)
            && row.confirmed
            && !live.missing
            && live.node == row.node
            && live.blob == row.blob
            && name == row.spot.name
            && e.stat == row.spot.stat
            && !self.exec_changed(row, entry)
            // サーバーの形に合わせて動かすものがない
            && self.tree.want.get(id.as_str()).is_none_or(|w| {
                w.not.is_some() || w.parent == row.spot.parent.as_deref() && (name == w.name || normal(name) == w.name)
            })
            // 見た時刻を書き直さなくてよい
            && !(e.hash.is_some() && too_close(e.stat.ctime, row.spot.seen) && self.i.now != row.spot.seen)
    }

    /// 3つともある
    fn both(&mut self, id: &Id, row: &Row, live: &Live, entry: usize, moved: bool, look: Look) {
        if self.seen.emptied.contains(id) {
            // 中のものをどうするか決まるまで、替わったことを控えに書かない。書くと、次から、ただ消えたように見える
            return;
        }
        if self.unchanged(id, row, live, entry, moved, look) {
            return;
        }
        let scanned = &self.i.scan[entry];
        let (newer_content, newer_place) = Self::ahead(row, live);
        let relation = match (row.turn(), live.turn()) {
            (Some(mine), Some(other)) => order(mine, other),
            _ => Order::Same,
        };
        let local = row.blob.is_some() && look == Look::Changed;
        let exec = self.exec_changed(row, entry);
        // 違う直しをした2つが、同じ中身になっている
        let met = local && live.blob.as_ref().is_some_and(|b| scanned.hash == Some(b.hash));

        // 両方で直した。フォルダのほうの名前を変えて、残す
        // 間が空きすぎて分からないときも、中身を替えられるなら、届いたあとでも残す
        let apart = relation == Order::Apart || relation == Order::Unknown && newer_content;
        if !met && (local && newer_content && relation != Order::Same || !local && apart && row.mine) {
            return self.aside(Some(id.clone()), entry);
        }

        let mut node = live.node.clone();
        let mut row_new = row.clone();
        row_new.spot = self.spot(entry, self.parent(entry).flatten());
        let mut put = false;
        let mut fix = false;

        // 場所
        if !newer_place {
            let Some((parent, name)) = self.moved_to(row, entry) else { return };
            let changed = moved && (&parent, &name) != (&row.node.parent, &row.node.name);
            if changed {
                (node.parent, node.name, node.place) = (parent, name, row.node.place + 1);
                put = true;
            } else if (&live.node.parent, &live.node.name) != (&row.node.parent, &row.node.name) {
                (node.parent, node.name, node.place) = (row.node.parent.clone(), row.node.name.clone(), row.node.place);
                (put, fix) = (true, true);
            }
        }
        (row_new.node.parent, row_new.node.name, row_new.node.place) =
            (node.parent.clone(), node.name.clone(), node.place.max(row.node.place));
        // 動かしたあとの場所は、サーバーが勝ったら、次に直す
        if newer_place && moved {
            row_new.spot.name = scanned.name.clone().unwrap_or_default();
        }

        // 中身
        let mut body = Body::Keep;
        let mut sending = None;
        let mut write = false;
        if let (Some(blob), Some(there)) = (&row.blob, &live.blob) {
            if met {
                row_new.blob = live.blob.clone();
                take(&mut row_new.node, &live.node);
                // 送ったあと、控えに書く前に落ちたときも、ここに来る。自分が直したものとして扱う
                (row_new.mine, row_new.again) = (true, false);
            } else if local || exec && !newer_content {
                let wait = blob.size.max(scanned.stat.size) > self.i.settings.large
                    && (self.i.now - row.sent_at).abs() < self.i.settings.large_wait;
                if wait || local && self.gate.restores(Topic::ChangedHere, id, &self.content_mark(entry)) {
                    self.waiting |= wait;
                    if !wait {
                        // 送らないと答えた。フォルダのほうをゴミ箱へ移し、サーバーのものを置く
                        self.trash.insert(id.clone(), entry);
                    }
                    return;
                }
                let hash = scanned.hash.unwrap_or(blob.hash);
                self.edit(&mut node, row, entry, live.node.content);
                if !local {
                    (node.past, node.mtime) = (row.node.past.clone(), row.node.mtime);
                }
                let (from, new) = self.body(entry, Some(hash));
                body = from;
                take(&mut row_new.node, &node);
                row_new.again = if local { row.mine } else { row.again };
                (row_new.blob, row_new.mine, row_new.sent_at) = (new, true, self.i.now);
                if local {
                    sending = Some(Subject {
                        id: id.clone(),
                        mark: self.content_mark(entry),
                        agreed: false,
                        must: false,
                        file: true,
                        bytes: scanned.stat.size,
                        path: self.path(entry),
                    });
                }
                put = true;
            } else if relation == Order::Older || relation == Order::Unknown && !newer_content {
                // 中身を直したあとに、知らない端末が名前だけを変えた。古い中身に戻さない
                take(&mut node, &row.node);
                body = self.body(entry, Some(blob.hash)).0;
                (put, fix) = (true, true);
            } else if relation == Order::Same && live.node.exec != row.node.exec && live.node.content < row.node.content {
                // 印だけを変えたあとに、同じことが起きた
                take(&mut node, &row.node);
                (put, fix) = (true, true);
            } else if live.missing && relation == Order::Same {
                // サーバーが中身をなくした。この端末にあるので、預け直す
                self.edit(&mut node, row, entry, live.node.content);
                body = Body::Send(entry);
                take(&mut row_new.node, &node);
                put = true;
            } else if relation != Order::Same {
                if live.missing {
                    self.notes.insert(Note::NoBody(id.clone()));
                } else {
                    write = true;
                }
            } else {
                row_new.blob = Some(there.clone());
                row_new.node.content = live.node.content.max(row.node.content);
                (row_new.node.past, row_new.node.mtime) = (live.node.past.clone(), live.node.mtime);
            }
        }

        if put {
            // 届く前に落ちて送り直しているだけの分は、数えない
            if fix && sending.is_none() && row.confirmed {
                let hour = (self.i.now - row.fixes.1).abs() < 3_600_000;
                row_new.fixes = if hour { (row.fixes.0 + 1, row.fixes.1) } else { (1, self.i.now) };
                if row_new.fixes.0 > 3 {
                    self.notes.insert(Note::Fighting(id.clone()));
                    return;
                }
            }
            row_new.confirmed = false;
            if let Some(p) = node.parent.as_ref().filter(|p| matches!(self.i.server.get(*p), Some(There::Gone(_)))) {
                self.revive.insert(p.clone());
            }
            let act = Act::Put { id: id.clone(), node, body, ver: Some(live.ver.clone()), row: Some(boxed(row_new)) };
            match sending {
                Some(subject) => self.sends.push((subject, entry, act)),
                None => self.acts.push(act),
            }
            return;
        }
        if write {
            if scanned.locked {
                self.waiting = true;
            } else {
                let mut new = placed(live);
                new.spot = row_new.spot;
                self.acts.push(Act::Replace { id: id.clone(), entry, old: self.before(entry), row: boxed(new) });
            }
            return;
        }
        if row.node.kind == Kind::File && live.node.exec != row.node.exec && live.node.content >= row.node.content {
            row_new.node.exec = live.node.exec;
            if scanned.exec.is_some_and(|x| x != live.node.exec) {
                // 開いている間は、控えも進めない。閉じたら、次に変える
                if scanned.locked {
                    self.waiting = true;
                    return;
                }
                self.acts.push(Act::Mode { id: id.clone(), entry, row: boxed(row_new) });
                return;
            }
        }
        // 控えの姿が進んだなら、前の姿が届いていたことは、当てにしない
        row_new.confirmed = !live.pending || row.confirmed && row_new.node == row.node;
        // サーバーの形に合わせて動かす
        // 外れるものは、動かさない（オフの中へ動いた件は、いまの場所から外す）
        if let Some(want) = self.tree.want.get(id.as_str()).filter(|w| w.not.is_none() && !self.outside.has(id)) {
            let parent = self.parent(entry);
            let same_name = scanned.name.as_deref().is_some_and(|n| n == want.name || normal(n) == want.name);
            if parent.as_ref().map(Option::as_deref) != Some(want.parent) || !same_name {
                let mut to = row_new.clone();
                (to.spot.parent, to.spot.name) = (want.parent.map(Into::into), want.name.to_string());
                self.moves.push((want.depth, id.clone(), entry, boxed(to)));
                return;
            }
        }
        // 見た時刻だけが違うなら、書かない
        let quiet = Row { spot: Spot { seen: row.spot.seen, ..row_new.spot.clone() }, ..row_new.clone() };
        if quiet != *row || scanned.hash.is_some() && too_close(scanned.stat.ctime, row.spot.seen) && self.i.now != row.spot.seen {
            self.acts.push(Act::Know { id: id.clone(), row: boxed(row_new) });
        }
    }

    /// サーバーから消えたフォルダ。中が全部消えるときだけ、フォルダごとゴミ箱へ
    fn gone_dirs(&mut self) {
        let mut dirs: Vec<(&Id, usize)> = Vec::new();
        for id in self.i.rows.keys() {
            if let (Some(There::Gone(_)), Here::At { entry, .. }) = (self.i.server.get(id), self.here(id))
                && self.i.rows[id].node.kind == Kind::Dir
                && !self.revive.contains(id)
            {
                dirs.push((id, entry));
            }
        }
        // 一覧では親が先なので、逆に見れば、中から決まる
        dirs.sort_by_key(|(_, entry)| std::cmp::Reverse(*entry));
        for (id, entry) in dirs {
            let mut all = !self.i.scan[entry].unread;
            let mut keep = false;
            for &e in self.inside.get(&Some(entry)).into_iter().flatten() {
                match &self.item[e] {
                    Some(child) if self.trash.contains_key(child) => {}
                    Some(child) => {
                        all = false;
                        // 中に、消えていないものがある
                        keep |= self.revive.contains(child)
                            || matches!(self.i.server.get(child), None | Some(There::Gone(_)))
                                && !self.i.rows.get(child).is_some_and(|r| r.confirmed);
                    }
                    None => {
                        let entry = &self.i.scan[e];
                        let sent = matches!(entry.sort, Sort::File | Sort::Dir) && !entry.name.as_deref().is_none_or(ignored);
                        all &= !sent;
                    }
                }
            }
            if keep {
                self.revive.insert(id.clone());
            } else if all {
                self.trash.insert(id.clone(), entry);
            }
        }
    }

    /// 同じ名前になった件
    fn renames(&mut self) {
        let busy: HashSet<&Id> = self.acts.iter().filter_map(put_id).chain(self.sends.iter().filter_map(|(_, _, a)| put_id(a))).collect();
        // この端末で動かしたか消したところなら、そちらを先に送る
        let still = |id: &Id| !self.i.rows.contains_key(id) || matches!(self.here(id), Here::At { moved: false, .. });
        let list: Vec<_> = self.tree.rename.iter().filter(|(id, _)| !busy.contains(id) && still(id)).collect();
        let mut out = Vec::new();
        for (id, name) in list {
            let live = self.live(id).expect("生きている件だけ");
            let mut node = live.node.clone();
            (node.name, node.place) = (name.clone(), node.place + 1);
            // 控えはそのまま。次に見たときに、サーバーが動かしたものとして、フォルダも動かす
            out.push(Act::Put { id: id.clone(), node, body: Body::Keep, ver: Some(live.ver.clone()), row: None });
        }
        self.acts.retain(|a| !matches!(a, Act::Know { id, .. } if self.tree.rename.contains_key(id) && self.i.rows.contains_key(id)));
        self.acts.extend(out);
    }

    fn revives(&mut self) {
        let list = std::mem::take(&mut self.revive);
        for id in &list {
            if matches!(self.i.server.get(id), Some(There::Strange | There::Consent(..))) {
                // 読めない形なので、作り直せない。中のものは、置かずに待つ
                self.notes.insert(Note::Unreadable(id.clone()));
                continue;
            }
            if self.live(id).is_some() || self.acts.iter().filter_map(put_id).any(|put| put == id) {
                continue;
            }
            if id == LOST && !self.i.rows.contains_key(id) {
                let node = Node {
                    kind: Kind::Dir,
                    name: LOST_NAME.into(),
                    parent: None,
                    place: 1,
                    content: 0,
                    past: Vec::new(),
                    made: 0,
                    mtime: 0,
                    exec: false,
                };
                self.acts.push(Act::Put { id: id.clone(), node, body: Body::Keep, ver: None, row: None });
                continue;
            }
            let Some(row) = self.i.rows.get(id) else { continue };
            if let Here::At { entry, .. } = self.here(id) {
                self.put_again(id, row, entry);
            } else {
                // フォルダにもない。件だけを作り直すと、次に置く
                self.acts.push(Act::Put { id: id.clone(), node: row.node.clone(), body: Body::Keep, ver: None, row: None });
                self.acts.push(Act::Forget { id: id.clone() });
            }
        }
        self.revive = list;
    }

    fn files(&self) -> usize {
        self.i.rows.iter().filter(|(id, r)| r.node.kind == Kind::File && !self.outside.has(id)).count()
    }

    /// 答えのとおりになったか、件の姿が答えたときから変わったと分かるまで、答えは捨てない。
    /// 「戻す」と決めた件は、この回から一覧に入らないので、書けなかったときに、次の回で答えがなくなる。
    /// 捨てると、残りが聞く数より少ないときに、聞かずに進む
    fn weigh(&mut self, topic: Topic, subjects: &[Subject]) -> BTreeSet<Id> {
        let pending = |id: &Id, mark: &Option<String>, answer: Answer| {
            let here = self.here(id);
            // まだ読んでいない、見えない
            let unsure = matches!(here, Here::Hidden | Here::At { look: Look::Wait, .. });
            let there = self.i.server.get(id);
            // サーバーの姿が分からない回。変わったとは言えないので、手元だけを見る
            let unknown = matches!(there, None | Some(There::Strange));
            self.i.rows.contains_key(id)
                && match topic {
                    // 書き直しが届いていない
                    Topic::DeletedThere => {
                        here != Here::Absent
                            && match there {
                                Some(There::Gone(gone)) => gone == mark,
                                // 番号がないと、この間の別の削除を見分けられない。「消してよい」は残さない
                                _ => unknown && (mark.is_some() || answer == Answer::Restore),
                            }
                    }
                    // 控えの行を、まだ消していない
                    Topic::DeletedHere => {
                        (unsure || here == Here::Absent)
                            && match there {
                                Some(There::Live(live)) => mark.as_ref() == Some(&live.ver),
                                _ => unknown,
                            }
                    }
                    Topic::ChangedHere => {
                        (unknown || matches!(there, Some(There::Live(_))))
                            && (unsure || matches!(here, Here::At { entry, look: Look::Changed, .. } if self.content_mark(entry) == *mark))
                    }
                }
        };
        let held: Vec<_> = self
            .gate
            .answers
            .iter()
            .filter(|((t, id), (mark, answer))| *t == topic && pending(id, mark, *answer))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let total = self.files();
        let pass = self.gate.weigh(topic, self.i.now, &self.i.settings.limits, subjects, total);
        self.gate.answers.extend(held);
        pass
    }

    /// 直した中身を送る。一度に多ければ聞く
    fn sends(&mut self) {
        let subjects: Vec<Subject> = self.sends.iter().map(|(s, _, _)| s.clone()).collect();
        let changed_back: Vec<Subject> = self
            .trash
            .iter()
            .filter(|(id, _)| self.live(id).is_some())
            .map(|(id, &e)| {
                let (id, mark) = (id.clone(), self.content_mark(e));
                Subject { id, mark, agreed: false, must: false, file: true, bytes: 0, path: self.path(e) }
            })
            .collect();
        let all: Vec<Subject> = subjects.into_iter().chain(changed_back).collect();
        let pass = self.weigh(Topic::ChangedHere, &all);
        for (subject, _, act) in std::mem::take(&mut self.sends) {
            if pass.contains(&subject.id) {
                self.acts.push(act);
            }
        }
    }

    fn moves(&mut self) {
        let mut list = std::mem::take(&mut self.moves);
        // 開いているものは、動かさないし、どいてもらわない。控えも進めないので、閉じたら、次に動かす
        let all = list.len();
        list.retain(|(_, _, entry, _)| !self.held_open(*entry));
        self.waiting |= list.len() < all;
        let mut stuck: HashMap<usize, (Id, Box<Row>)> = HashMap::new();
        // どいてもらうもの
        let mut shift = BTreeSet::new();
        list.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        // 行き先に、動かないものがある件は、待つ。待つ件が増えると、ほかも待つことがある
        loop {
            let leaving: HashSet<usize> = list.iter().map(|(_, _, e, _)| *e).collect();
            let before = list.len();
            let mut blocked = Vec::new();
            list.retain_mut(|(_, id, entry, row)| {
                let at = match &row.spot.parent {
                    None => Some(None),
                    Some(p) => match self.here(p) {
                        Here::At { entry, .. } if self.ready.contains(p) => Some(Some(entry)),
                        _ => None,
                    },
                };
                // 置くのを待っているフォルダへは、次に動かす
                let Some(at) = at else {
                    stuck.insert(*entry, (id.clone(), row.clone()));
                    return false;
                };
                let want = key(&row.spot.name);
                let other = self
                    .inside
                    .get(&at)
                    .into_iter()
                    .flatten()
                    .find(|&&e| e != *entry && !leaving.contains(&e) && self.i.scan[e].name.as_ref().is_some_and(|n| key(n) == want));
                // 消えるのを待っているフォルダと、同じ名前になる。隣に出してから、名前を変える。
                // 中のものが、ここへ出てくるのを待っていることがあるので、ただ待つと止まる
                if let Some(&e) = other
                    && (self.holds(e, *entry)
                        || self.item[e].as_ref().is_some_and(|id| matches!(self.i.server.get(id), Some(There::Gone(_)))))
                {
                    let names: HashSet<String> = self
                        .inside
                        .get(&at)
                        .into_iter()
                        .flatten()
                        .filter(|&e| e != entry)
                        .filter_map(|&e| self.i.scan[e].name.as_deref().map(key))
                        .collect();
                    row.spot.name = numbered(&row.spot.name, |k| names.contains(k));
                    // もうどいてあれば、待つ
                    return self.i.scan[*entry].up != at || self.i.scan[*entry].name.as_deref().map(key) != Some(key(&row.spot.name));
                }
                match other {
                    Some(&e) if stuck.contains_key(&e) => drop(shift.insert(e)),
                    Some(&e) if self.item[e].is_none() => blocked.push(id.clone()),
                    _ => {}
                }
                other.is_none()
            });
            self.notes.extend(blocked.into_iter().map(Note::Blocked));
            if list.len() == before {
                break;
            }
        }
        self.stuck = stuck;
        shift.into_iter().for_each(|e| self.shift(e));
        for (_, id, entry, row) in list {
            self.taken.entry(row.spot.parent.clone()).or_default().insert(key(&row.spot.name));
            self.acts.push(Act::Move { id, entry, row });
        }
    }

    /// 行き先がまだないものに、いまの場所の別の名前で、どいてもらう。どかないと、互いに待って止まることがある
    fn shift(&mut self, entry: usize) {
        let Some((id, mut row)) = self.stuck.remove(&entry) else { return };
        let parent = self.parent(entry).flatten();
        row.spot = self.spot(entry, parent.clone());
        let name = row.spot.name.clone();
        let mut used = HashSet::new();
        row.spot.name = loop {
            let new = numbered(&name, |k| used.contains(k));
            if !self.is_taken(entry, &key(&new)) {
                break new;
            }
            used.insert(key(&new));
        };
        self.taken.entry(parent).or_default().insert(key(&row.spot.name));
        self.acts.push(Act::Move { id, entry, row });
    }

    /// まだ置いていない件を置く
    fn makes(&mut self) {
        let adopted: HashSet<&str> = self.item.iter().flatten().map(String::as_str).collect();
        let mut list: Vec<(&str, &crate::tree::Want)> = self
            .tree
            .want
            .iter()
            .map(|(id, w)| (*id, w))
            .filter(|(id, _)| !self.i.rows.contains_key(*id) && !adopted.contains(id) && !self.outside.has(id))
            .collect();
        if list.is_empty() {
            return;
        }
        list.sort_by_key(|(id, w)| (w.depth, *id));
        let mut used: HashMap<Option<&str>, HashMap<String, usize>> = HashMap::new();
        for (e, entry) in self.i.scan.iter().enumerate() {
            let parent = match entry.up {
                None => None,
                Some(up) => match &self.item[up] {
                    None => continue,
                    some => some.as_deref(),
                },
            };
            if let Some(name) = &entry.name {
                used.entry(parent).or_default().insert(key(name), e);
            }
        }
        let mut made: Vec<Act> = Vec::new();
        let mut shift = BTreeSet::new();
        let mut ready: HashSet<&str> = self.ready.iter().map(String::as_str).collect();
        for (id, want) in list {
            match want.not {
                Some(Why::Long) => drop(self.notes.insert(Note::TooLong(id.into()))),
                Some(_) => {}
                None => {
                    if want.parent.is_some_and(|p| !ready.contains(p)) {
                        continue;
                    }
                    let live = self.i.server[id].as_live().expect("want にあるのは、生きている件だけ");
                    if live.missing {
                        self.notes.insert(Note::NoBody(id.into()));
                        continue;
                    }
                    let name = key(&want.name);
                    let there = used.get(&want.parent);
                    if let Some(&e) = there.and_then(|u| u.get(&name)) {
                        if self.stuck.contains_key(&e) {
                            shift.insert(e);
                        } else if self.item[e].is_none() {
                            self.notes.insert(Note::Blocked(id.into()));
                        }
                        continue;
                    }
                    if self.taken.get(&want.parent.map(Id::from)).is_some_and(|t| t.contains(&name)) {
                        continue;
                    }
                    let mut row = placed(live);
                    (row.spot.parent, row.spot.name) = (want.parent.map(Into::into), want.name.to_string());
                    if live.node.kind == Kind::Dir {
                        ready.insert(id);
                    }
                    made.push(Act::Make { id: id.into(), row: boxed(row) });
                }
            }
        }
        shift.into_iter().for_each(|e| self.shift(e));
        self.acts.extend(made);
    }

    /// フォルダから消えたものを、サーバーからも消す
    fn deletes(&mut self) {
        // 残るものが入っているフォルダは、消さずに置き直す
        let mut inside: HashMap<&Id, Vec<&Id>> = HashMap::new();
        for (id, there) in self.i.server {
            if let Some(parent) = there.as_live().and_then(|l| l.node.parent.as_ref()) {
                inside.entry(parent).or_default().push(id);
            } else if matches!(there, There::Strange) {
                // どこに入っているか分からないので、フォルダは1つも消さない
                inside.entry(id).or_default();
            }
        }
        let strange = self.i.server.values().any(|t| matches!(t, There::Strange));
        let mut kept: Vec<Id> = Vec::new();
        loop {
            let stay: Vec<Id> = self
                .deletes
                .keys()
                .filter(|id| self.i.rows[*id].node.kind == Kind::Dir)
                .filter(|id| inside.get(id).into_iter().flatten().any(|c| !self.deletes.contains_key(*c)))
                .cloned()
                .collect();
            if stay.is_empty() {
                break;
            }
            self.deletes.retain(|id, _| !stay.contains(id));
            kept.extend(stay);
        }
        // 中のものが見えないだけか、この端末で外へ動かしたところなら、置き直さずに待つ
        let wait = |id: &Id| {
            inside.get(id).into_iter().flatten().any(|c| match (self.i.rows.get(*c), self.here(c)) {
                (Some(_), Here::Hidden) => true,
                (Some(row), Here::At { moved, .. }) => moved && self.live(c).is_some_and(|l| !Self::ahead(row, l).1),
                _ => false,
            })
        };
        let again: Vec<Act> = kept.iter().filter(|id| !wait(id)).map(|id| Act::Forget { id: id.clone() }).collect();
        self.acts.extend(again);

        let subjects: Vec<Subject> = self
            .deletes
            .iter()
            .map(|(id, ver)| {
                let blob = &self.i.rows[id].blob;
                // 届いている答えは、使わない。ほかの端末が消した分への答えで、この端末でなくなったものには効かない
                Subject {
                    id: id.clone(),
                    mark: Some(ver.clone()),
                    agreed: false,
                    must: blob.is_some() && self.emptied(id),
                    file: blob.is_some(),
                    bytes: blob.as_ref().map_or(0, |b| b.size),
                    path: self.row_path(id),
                }
            })
            .collect();
        let mut pass = self.weigh(Topic::DeletedHere, &subjects);
        pass.retain(|id| {
            let row = &self.i.rows[id];
            let moving = row.blob.as_ref().is_some_and(|b| self.i.moving.contents.contains(&b.hash));
            !moving
                && !(row.blob.is_some() && self.i.moving.numbers.contains(&row.spot.stat.ino))
                && !(strange && row.node.kind == Kind::Dir)
        });
        // 送る前の待ちと、移した先が届くのを待っている分。聞いているなら質問が出る。
        // 読めない件があるときのフォルダは、次にすることが決まっていないので、数えない
        let held = |id: &Id| !pass.contains(id) && !(strange && self.i.rows[id].node.kind == Kind::Dir);
        self.waiting |= !self.gate.questions.contains_key(&Topic::DeletedHere) && self.deletes.keys().any(held);
        // 中が残るなら、フォルダも残す
        let mut order: Vec<(usize, Id)> = pass.iter().map(|id| (self.row_depth(id), id.clone())).collect();
        order.sort_by(|a, b| b.cmp(a));
        let mut sent: HashSet<Id> = HashSet::new();
        let (mut acts, mut marks) = (Vec::new(), Vec::new());
        for (_, id) in order {
            // 中から先に消す。途中まで届いた端末が、親だけがないと見て、作り直さないように
            if inside.get(&id).into_iter().flatten().all(|c| sent.contains(*c)) {
                let (ver, mark) = (self.deletes[&id].clone(), (self.fresh)());
                if self.gate.allows(Topic::DeletedHere, &id, &Some(ver.clone())) {
                    marks.push(crate::consent::mark(&mark, &ver));
                }
                acts.push(Act::Delete { id: id.clone(), ver, mark });
                sent.insert(id);
            }
        }
        // 答えを先に送る。あとだと、消えたことだけが届いた端末が、聞いてしまう
        self.agree(&marks);
        self.acts.extend(acts);
        self.arrived(&sent);
    }
    /// 手元で消えて、まだ消せない件も、送った中身が届いていれば控えに書く。
    /// 書かないと、もう片方のまとまりの同じ中身の削除と、互いに「移している途中」と見て待ち合う
    fn arrived(&mut self, sent: &HashSet<Id>) {
        let known: Vec<Act> = self
            .deletes
            .keys()
            .filter(|id| !sent.contains(*id))
            .filter_map(|id| {
                let (row, live) = (&self.i.rows[id], self.live(id)?);
                let same = matches!((row.turn(), live.turn()), (Some(a), Some(b)) if a.hash == b.hash && order(a, b) == Order::Same);
                (!row.confirmed && !live.pending && !live.missing && same)
                    .then(|| Act::Know { id: id.clone(), row: boxed(Row { confirmed: true, ..row.clone() }) })
            })
            .collect();
        self.acts.extend(known);
    }
    /// 本人の「消してよい」を、ほかの端末に伝える
    fn agree(&mut self, marks: &[String]) {
        for some in marks.chunks(crate::consent::MOST) {
            let id = (self.fresh)();
            self.acts.push(Act::Agree { id, data: crate::consent::write(self.i.now, some) });
        }
    }
    /// 自分で読めない形のものは、書かない
    fn readable(&mut self) {
        let notes = &mut self.notes;
        self.acts.retain(|act| match act {
            Act::Put { id, node, .. } if crate::node::read(&crate::node::write(node)).is_none() => {
                notes.insert(Note::Spent(id.clone()));
                false
            }
            _ => true,
        });
    }
    /// 入っていたフォルダのどれかが、別の空のフォルダに替わっている
    fn emptied(&self, id: &Id) -> bool {
        let up = |id: &Id| self.i.rows.get(id).and_then(|r| r.spot.parent.as_ref());
        std::iter::successors(up(id), |&id| up(id)).take(1000).any(|id| self.seen.emptied.contains(id))
    }
    /// ほかの端末で消えた分への答えを伝え、古い答えを片づける
    fn answers(&mut self) {
        // もう一度消し直された分や、ほかの端末が先に伝えた分は、いらない。伝えるのは1回だけ。届かなければ、ほかの端末が聞く
        let owed = std::mem::take(&mut self.gate.owed);
        let gone: HashSet<&str> = self.i.server.values().filter_map(|t| if let There::Gone(m) = t { m.as_deref() } else { None }).collect();
        let marks: Vec<String> = owed.into_iter().filter(|m| gone.contains(m.as_str()) && !self.agreed.contains(m.as_str())).collect();
        self.agree(&marks);
        for (id, there) in self.i.server {
            if let There::Consent(c, ver) = there
                && c.at.is_some_and(|at| (self.i.now - at).abs() > crate::consent::KEEP)
            {
                let mark = (self.fresh)();
                self.acts.push(Act::Delete { id: id.clone(), ver: ver.clone(), mark });
            }
        }
    }
    fn row_depth(&self, id: &Id) -> usize {
        std::iter::successors(self.i.rows.get(id), |r| self.i.rows.get(r.node.parent.as_ref()?)).take(1000).count()
    }

    /// サーバーから消えたものを、ゴミ箱へ
    fn trash(&mut self) {
        let subjects: Vec<Subject> = self
            .trash
            .iter()
            .filter(|(id, _)| self.live(id).is_none())
            .map(|(id, &e)| {
                let blob = &self.i.rows[id].blob;
                let mark = match self.i.server.get(id) {
                    Some(There::Gone(mark)) => mark.clone(),
                    _ => None,
                };
                let agreed = mark.as_deref().is_some_and(|m| self.agreed.contains(m));
                Subject {
                    id: id.clone(),
                    mark,
                    agreed,
                    must: false,
                    file: blob.is_some(),
                    bytes: blob.as_ref().map_or(0, |b| b.size),
                    path: self.path(e),
                }
            })
            .collect();
        let mut pass = self.weigh(Topic::DeletedThere, &subjects);
        pass.extend(self.trash.keys().filter(|id| self.live(id).is_some()).cloned());
        let mut list: Vec<(usize, Id)> = self.trash.iter().map(|(id, &e)| (e, id.clone())).collect();
        list.sort();
        let mut covered: HashSet<usize> = HashSet::new();
        for (entry, id) in list {
            if covered.contains(&entry) {
                continue;
            }
            let Some(under) = self.under(entry, &pass) else {
                self.waiting |= self.held_open(entry);
                continue;
            };
            covered.extend(&under);
            let old = under.iter().map(|&e| (e, self.before(e))).collect();
            let all = under.iter().filter_map(|&e| self.item[e].clone()).collect();
            self.acts.push(Act::Trash { id, entry, old, all });
        }
    }
    /// オフで外すもの。中から先に。中に何か残るフォルダは、残す
    fn removes(&mut self) {
        let list = std::mem::take(&mut self.removable);
        if list.is_empty() {
            return;
        }
        // 控えで、フォルダの中にあるもの。見えないものや、送らない名前に変えたものは、一覧からは分からない
        let mut held: HashMap<&Id, Vec<&Id>> = HashMap::new();
        for (id, row) in self.i.rows {
            if let Some(parent) = &row.spot.parent {
                held.entry(parent).or_default().push(id);
            }
        }
        let mut going: HashSet<Id> = HashSet::new();
        // 一覧では親が先なので、逆に見れば、中から決まる
        for (entry, id) in list.into_iter().rev() {
            let scanned = &self.i.scan[entry];
            let full = self.i.rows[&id].node.kind == Kind::Dir
                && (scanned.unread
                    || self.inside.get(&Some(entry)).into_iter().flatten().any(|&e| match &self.item[e] {
                        Some(child) => !going.contains(child),
                        // 残っていてよいのは、送らない名前のふつうのファイルだけ。フォルダやリンクには、本人のものがあるかもしれない
                        None => {
                            let inner = &self.i.scan[e];
                            !(inner.sort == Sort::File && inner.name.as_deref().is_some_and(ignored))
                        }
                    })
                    || held.get(&id).into_iter().flatten().any(|&c| !going.contains(c) && self.here(c) != Here::Absent));
            if full || self.held_open(entry) || self.in_unsent_move(entry) {
                self.waiting = true;
                continue;
            }
            self.acts.push(Act::Remove { id: id.clone(), entry, old: self.before(entry) });
            going.insert(id);
        }
    }
    /// 手元で上にあるフォルダの、場所の変更が、まだ届いていない
    fn in_unsent_move(&self, entry: usize) -> bool {
        let mut up = self.i.scan[entry].up;
        while let Some(e) = up {
            if let Some(id) = &self.item[e]
                && let (Some(row), Some(live)) = (self.i.rows.get(id), self.live(id))
                && (live.pending
                    || matches!(self.here(id), Here::At { moved: true, .. })
                        && !Self::ahead(row, live).1
                        && self.moved_to(row, e).is_none_or(|to| (&to.0, &to.1) != (&row.node.parent, &row.node.name)))
            {
                return true;
            }
            up = self.i.scan[e].up;
        }
        false
    }
    fn cleared(&self) -> BTreeSet<Id> {
        let rows = self.i.rows.keys().map(String::as_str);
        self.outside.cleared(&rows.chain(self.item.iter().flatten().map(String::as_str)).collect())
    }
    /// 中の全部を、いまゴミ箱へ移してよければ、その一覧
    fn under(&self, entry: usize, pass: &BTreeSet<Id>) -> Option<Vec<usize>> {
        let mut out = Vec::new();
        let mut left = vec![entry];
        while let Some(e) = left.pop() {
            if self.i.scan[e].locked || self.item[e].as_ref().is_some_and(|id| !pass.contains(id)) {
                return None;
            }
            out.push(e);
            left.extend(self.inside.get(&Some(e)).into_iter().flatten());
        }
        Some(out)
    }
}

fn put_id(act: &Act) -> Option<&Id> {
    match act {
        Act::Put { id, .. } => Some(id),
        _ => None,
    }
}

fn take(node: &mut Node, from: &Node) {
    (node.content, node.past, node.mtime, node.exec) = (from.content, from.past.clone(), from.mtime, from.exec);
}

/// サーバーのとおりに置いたときの控え。場所は、使う側が入れる
fn placed(live: &Live) -> Row {
    Row {
        node: live.node.clone(),
        blob: live.blob.clone(),
        spot: Spot { parent: None, name: String::new(), stat: Stat::default(), seen: 0 },
        mine: false,
        again: false,
        confirmed: !live.pending,
        sent_at: 0,
        fixes: (0, 0),
    }
}

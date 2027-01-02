//! フォルダを持ち、見直し1回を順に進める。

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

use eisdrive::gate::{self, Gate, Health, Question};
use eisdrive::node::Kind;
use eisdrive::off::{self, Off, Stage};
use eisdrive::plan::{self, Act, Input, Moving, Plan, Settings};
use eisdrive::ports::{Ask, Bin, Disk};
use eisdrive::seen::find_beside;
use eisdrive::state::{Rows, Scan, Server, Sort, Stat, There};
use eisdrive::tree::LOST;
use eisdrive::{Hash, Id};
use eisdrive_disk::local::OWN;
use eisdrive_disk::write::{Journal, Marked, Writer};
use eisdrive_store::{Area, Change, Store};

use crate::Remote;

/// 本人に見せること。道の名前が入るので、ログには出さない
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Note {
    pub area: Area,
    /// そろえるフォルダからの道。分からなければ空
    pub path: String,
    pub why: Why,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    NotSent,
    Full,
    Nearly,
    TooLong,
    Blocked,
    NoBody,
    Fighting,
    Unreadable,
    Spent,
    Vanished,
    /// 名前や場所を、サーバーに合わせられなかった
    Stuck,
    /// `old/` に残った本人のものを、まだフォルダに戻せない
    NotRestored,
    /// この件の動きがエラーになった。間を空けて、また試す
    Failed(io::ErrorKind),
}

/// フォルダを止めている理由
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stop {
    /// [`Engine::adopt`] をまだ呼んでいない
    NotAdopted,
    Missing,
    Replaced,
    Empty,
    /// ほかの端末のフォルダになっている
    OtherTerminal,
    /// サーバーとの同期が、まだ終わっていない
    NotReady,
    /// 開き直したときの続きが、できていない
    Recovery,
    /// 手元の記録のエラー
    Records,
    /// ディスクがいっぱいなど、この回を続けられないエラー
    Failed(io::ErrorKind),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Running,
    Stopped(Stop),
}

/// 見直し1回の結果
#[derive(Debug, Default)]
pub struct Report {
    /// したことの数
    pub done: usize,
    /// 次に見るまでの時間の目安（ミリ秒）
    pub next: i64,
    pub folders: Vec<(Area, State)>,
    pub notes: Vec<Note>,
    /// することが決まっているのに、待っていて、`done` にも `notes` にも出ないものがある（消すのを待っている、
    /// 失敗して次に試すまでの間、など）。そろったとは言えない。本人に聞いている分は入れない
    pub waiting: bool,
}

#[derive(Debug)]
pub enum AdoptError {
    /// [`Engine::add`] していないまとまり
    Unknown,
    /// ほかの端末のフォルダか、分からない形の `.eisdrive/` がある
    Taken,
    Io(io::Error),
    Records(eisdrive_store::Error),
}

impl std::fmt::Display for AdoptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdoptError::Unknown => f.write_str("設定にないフォルダ"),
            AdoptError::Taken => f.write_str("ほかの端末が使っているフォルダ"),
            AdoptError::Io(e) => write!(f, "{}", e.kind()),
            AdoptError::Records(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for AdoptError {}
impl From<io::Error> for AdoptError {
    fn from(e: io::Error) -> Self {
        AdoptError::Io(e)
    }
}
impl From<eisdrive_store::Error> for AdoptError {
    fn from(e: eisdrive_store::Error) -> Self {
        AdoptError::Records(e)
    }
}

/// [`Engine::turn_off`]、[`Engine::turn_on`]、[`Engine::off`] の失敗
#[derive(Debug)]
pub enum OffError {
    /// サーバーの姿で生きているフォルダではないか、オフにできないもの
    NotFolder,
    /// サーバーとの同期が、まだ終わっていない
    NotReady,
    Io(io::Error),
    Records(eisdrive_store::Error),
}

impl std::fmt::Display for OffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OffError::NotFolder => f.write_str("オフにできないもの"),
            OffError::NotReady => f.write_str("サーバーとの同期が終わっていない"),
            OffError::Io(e) => write!(f, "{}", e.kind()),
            OffError::Records(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for OffError {}
impl From<io::Error> for OffError {
    fn from(e: io::Error) -> Self {
        OffError::Io(e)
    }
}
impl From<eisdrive_store::Error> for OffError {
    fn from(e: eisdrive_store::Error) -> Self {
        OffError::Records(e)
    }
}

/// この回の途中で、続けられなくなった
#[derive(Debug)]
pub(crate) enum Halt {
    /// このフォルダだけ止める
    Folder(Stop),
    /// この回を止める
    Round(Stop),
}

impl From<eisdrive_store::Error> for Halt {
    fn from(_: eisdrive_store::Error) -> Halt {
        Halt::Round(Stop::Records)
    }
}

/// 動きの失敗
#[derive(Debug)]
pub(crate) enum Fail {
    /// この件だけを飛ばす
    One(io::ErrorKind),
    Halt(Halt),
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Fail {
        use io::ErrorKind::*;
        if e.get_ref().is_some_and(|inner| inner.is::<eisdrive_store::Error>()) {
            Fail::Halt(Halt::Round(Stop::Records))
        } else if matches!(e.kind(), StorageFull | QuotaExceeded) {
            Fail::Halt(Halt::Round(Stop::Failed(e.kind())))
        } else {
            Fail::One(e.kind())
        }
    }
}
impl From<eisdrive_store::Error> for Fail {
    fn from(e: eisdrive_store::Error) -> Fail {
        Fail::Halt(e.into())
    }
}

/// 失敗した動きの、次に試す時刻
pub(crate) struct Retry {
    pub at: i64,
    pub wait: i64,
    /// 失敗したときの、相手の姿。変わったら、すぐ試す
    pub sign: u64,
}

pub(crate) struct Folder<D> {
    pub area: Area,
    pub disk: D,
    pub settings: Settings,
    /// 読んだハッシュ。番号 → 姿とハッシュ
    pub hashes: HashMap<u64, (Stat, Hash)>,
    /// 件と動きの種類ごとの、失敗
    pub retries: HashMap<(String, u8), Retry>,
    pub recovered: bool,
}

/// この回で見たフォルダ
pub(crate) struct View {
    pub rows: Rows,
    pub scan: Scan,
}

pub struct Engine<D: Disk, B: Bin, R: Remote, A: Ask> {
    pub(crate) store: Store,
    pub(crate) folders: Vec<Folder<D>>,
    pub(crate) bin: B,
    pub(crate) remote: R,
    ask: A,
    pub(crate) random: Box<dyn FnMut() -> [u8; 16]>,
}

pub(crate) fn hex(bytes: [u8; 16]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

const IDLE: i64 = 60_000;

impl<D: Disk, B: Bin, R: Remote, A: Ask> Engine<D, B, R, A> {
    /// `random` は、新しい件の ID、削除の番号、端末の番号に使う。使い回さない乱数を返す
    pub fn new(store: Store, bin: B, remote: R, ask: A, random: Box<dyn FnMut() -> [u8; 16]>) -> Self {
        Engine { store, folders: Vec::new(), bin, remote, ask, random }
    }

    /// そろえるフォルダを足す。まとまりごとに1つで、2度目は置き換える
    pub fn add(&mut self, area: Area, disk: D, settings: Settings) {
        self.folders.retain(|f| f.area != area);
        self.folders.push(Folder { area, disk, settings, hashes: HashMap::new(), retries: HashMap::new(), recovered: false });
        self.folders.sort_by_key(|f| f.area == Area::Family);
    }

    /// フォルダを使い始める。印（`.eisdrive/id`）のないフォルダだけ。印を書く前に落ちたら、もう一度呼ぶ。
    /// 前のフォルダの控えは空にする（新しいフォルダにないものを、消したことにしない）
    pub fn adopt(&mut self, area: Area) -> Result<(), AdoptError> {
        let at = self.folders.iter().position(|f| f.area == area).ok_or(AdoptError::Unknown)?;
        let random = (self.random)();
        let folder = &mut self.folders[at];
        let space = self.store.space(area);
        let root = folder.disk.root()?;
        if !root.there {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        if folder.disk.stat(&Path::new(OWN).join("id"))?.is_some() {
            let same = space.known()?.is_some_and(|k| {
                (k.device, k.ino) == (root.device, root.ino) && root.mark.is_some_and(|(terminal, _)| terminal == k.mark.0)
            });
            return if same { Ok(()) } else { Err(AdoptError::Taken) };
        }
        space.clear()?;
        let terminal = u64::from_le_bytes(random[..8].try_into().expect("8バイト"));
        let known = space.adopt(root.device, root.ino, terminal)?;
        let mut journal = space.journal();
        let mut writer = Writer { disk: &folder.disk, journal: &mut journal, bin: &self.bin };
        folder.recovered = false;
        match writer.mark(known.terminal, known.count)? {
            Marked::Written => Ok(()),
            Marked::Other(_) => Err(AdoptError::Taken),
        }
    }

    /// フォルダ `id` をオフにする。手元から外すのは、次の見直しから。
    /// サーバーの姿で生きているフォルダだけ。いちばん上（まとまり全体）と「戻したもの」は断る
    pub fn turn_off(&mut self, area: Area, id: &str) -> Result<(), OffError> {
        let server = self.remote.state(area)?.ok_or(OffError::NotReady)?;
        let folder = server.get(id).and_then(There::as_live).is_some_and(|l| l.node.kind == Kind::Dir);
        if !folder || id == LOST {
            return Err(OffError::NotFolder);
        }
        let space = self.store.space(area);
        // もうオフなら、段階を戻さない
        if !space.off()?.contains_key(id) {
            space.apply(&Change { off: &[(id.into(), Some(Stage::Removing))], ..Change::default() })?;
        }
        Ok(())
    }

    /// フォルダをオンに戻す。消えている件でもできる
    pub fn turn_on(&mut self, area: Area, id: &str) -> Result<(), OffError> {
        Ok(self.store.space(area).apply(&Change { off: &[(id.into(), None)], ..Change::default() })?)
    }

    /// いまオフのフォルダ
    pub fn off(&self, area: Area) -> Result<Off, OffError> {
        Ok(self.store.space(area).off()?)
    }

    /// 手元の記録がためた控えを捨てる。中身は変わらない
    pub fn release_memory(&self) {
        self.store.release_memory();
    }

    /// 見直し1回
    pub fn look(&mut self, now: i64) -> Report {
        let mut report = Report { next: IDLE, ..Report::default() };
        let mut states: Vec<State> = vec![State::Running; self.folders.len()];
        if let Err(stop) = self.round(now, &mut states, &mut report) {
            for state in states.iter_mut().filter(|s| **s == State::Running) {
                *state = State::Stopped(stop);
            }
        }
        report.folders = self.folders.iter().zip(states).map(|(f, s)| (f.area, s)).collect();
        // 質問は、保存してあるものを出す
        let gates: Vec<Gate> = [Area::Mine, Area::Family].iter().filter_map(|&a| self.store.space(a).gate().ok()).collect();
        let questions: Vec<&Question> = gates.iter().flat_map(|g| g.questions.values()).collect();
        self.ask.show(&questions);
        report
    }

    /// 答えを、番号の合う `Gate` に渡して、すぐ保存する
    fn answers(&mut self) -> Result<(), Stop> {
        let answers = self.ask.answers();
        if answers.is_empty() {
            return Ok(());
        }
        for area in [Area::Mine, Area::Family] {
            let space = self.store.space(area);
            let mut gate = space.gate().map_err(|_| Stop::Records)?;
            let mut any = false;
            for &(no, answer) in &answers {
                any |= gate.answer(no, answer);
            }
            if any {
                space.apply(&Change { gate: Some(&gate), ..Change::default() }).map_err(|_| Stop::Records)?;
            }
        }
        Ok(())
    }

    /// `Err` は、この回の全部を止める理由
    fn round(&mut self, now: i64, states: &mut [State], report: &mut Report) -> Result<(), Stop> {
        self.answers()?;
        let count = self.folders.len();
        let mut views: Vec<Option<View>> = Vec::new();
        for (i, state) in states.iter_mut().enumerate().take(count) {
            views.push(match self.view(i, now) {
                Ok(view) => Some(view),
                Err(Halt::Folder(stop)) => {
                    *state = State::Stopped(stop);
                    None
                }
                Err(Halt::Round(stop)) => return Err(stop),
            });
        }
        // 見分けは、まとまりごとに1回だけ。`Moving` と計画の両方で使う
        // もう片方の控えは、そちらへ上に動かしたものを見分けるのに使う。番号はディスクごとなので、使い始めたときの
        // ディスクが同じと分かるときだけ。止まっているフォルダの分は、記録から読む
        let mut disks = Vec::new();
        for folder in &self.folders {
            let known = self.store.space(folder.area).known().map_err(|_| Stop::Records)?;
            disks.push(known.map(|k| k.device));
        }
        let together = disks.iter().all(|d| d.is_some() && *d == disks[0]);
        let mut stopped: Vec<Option<Rows>> = Vec::new();
        for (i, view) in views.iter().enumerate() {
            let rows = || self.store.space(self.folders[i].area).rows().map_err(|_| Stop::Records);
            stopped.push(if view.is_none() && together { Some(rows()?) } else { None });
        }
        let rows_of = |j: usize| views[j].as_ref().map(|v| &v.rows).or(stopped[j].as_ref());
        let mut seens: Vec<_> = views
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let other = (0..count).find(|&j| j != i && together).and_then(rows_of);
                v.as_ref().map(|v| find_beside(&v.rows, &v.scan, other))
            })
            .collect();
        // `Moving` は、もう片方の計画が使う。まとまりが1つなら作らない
        let moving: Vec<Option<Moving>> = views
            .iter()
            .zip(&seens)
            .map(|(v, seen)| match (v, seen) {
                (Some(v), Some(seen)) if count > 1 => Some(Moving::from_seen(seen, &v.rows, &v.scan)),
                _ => None,
            })
            .collect();
        let empty = Moving::default();

        let mut plans: Vec<Option<(Plan, Server)>> = Vec::new();
        for i in 0..count {
            let (Some(view), Some(seen)) = (&views[i], seens[i].take()) else {
                plans.push(None);
                continue;
            };
            let area = self.folders[i].area;
            let server = match self.remote.state(area) {
                Ok(Some(server)) => server,
                Ok(None) => {
                    states[i] = State::Stopped(Stop::NotReady);
                    plans.push(None);
                    continue;
                }
                Err(e) => return Err(Stop::Failed(e.kind())),
            };
            // もう片方は、設定にあるものだけを数える
            let other = (0..count).find(|&j| j != i);
            let blind = other.is_some_and(|j| moving[j].is_none());
            let other = other.and_then(|j| moving[j].as_ref()).unwrap_or(&empty);
            let space = self.store.space(area);
            let mut gate = space.gate().map_err(|_| Stop::Records)?;
            self.store.number(&mut gate).map_err(|_| Stop::Records)?;
            let off = space.off().map_err(|_| Stop::Records)?;
            let input = Input {
                now,
                settings: &self.folders[i].settings,
                rows: &view.rows,
                scan: &view.scan,
                server: &server,
                moving: other,
                off: &off,
            };
            let random = &mut self.random;
            let mut plan = plan::plan_seen(&input, seen, &mut gate, &mut || hex(random()));
            space.apply(&Change { gate: Some(&gate), ..Change::default() }).map_err(|_| Stop::Records)?;
            // 移した先が分からないので、消さない
            if blind {
                plan.acts.retain(|a| !matches!(a, Act::Delete { .. }));
            }
            plans.push(Some((plan, server)));
        }

        for i in 0..count {
            let (Some(view), Some((plan, server))) = (&views[i], &plans[i]) else { continue };
            self.notes(i, view, plan, server, report);
            // この回の仕事が全部済んだかは、このフォルダの分だけで見る
            let waited = std::mem::take(&mut report.waiting);
            let done = self.carry_out(i, now, view, plan, server, report).and_then(|()| self.tidy_old(i, now, report));
            let all = !report.waiting;
            report.waiting |= waited | plan.waiting;
            // 途中で止めると記録が残る。次の見直しは、続きをしてから
            if done.is_err() {
                self.folders[i].recovered = false;
            }
            let done = done.and_then(|()| if all { self.cleared(i, plan) } else { Ok(()) });
            match done {
                Ok(()) => {}
                Err(Halt::Folder(stop)) => states[i] = State::Stopped(stop),
                Err(Halt::Round(stop)) => return Err(stop),
            }
        }
        if report.done > 0 {
            report.next = report.next.min(1000);
        }
        Ok(())
    }

    /// 外し終わったオフのフォルダを進める。失敗や、残った記録があれば、次の見直しに任せる
    fn cleared(&mut self, i: usize, plan: &Plan) -> Result<(), Halt> {
        let folder = &self.folders[i];
        if plan.cleared.is_empty() || !folder.recovered {
            return Ok(());
        }
        let space = self.store.space(folder.area);
        if !space.journal().open().map_err(halt)?.is_empty() {
            return Ok(());
        }
        let off: Vec<_> = plan.cleared.iter().map(|id| (id.clone(), Some(Stage::Removed))).collect();
        Ok(space.apply(&Change { off: &off, ..Change::default() })?)
    }

    /// フォルダが空でも、控えに残るのがオフで外れるものだけなら、おかしくない。
    /// それは、サーバーの姿がないと分からないので、なければ止めたままにする
    pub(crate) fn health(&mut self, i: usize) -> Result<Health, Halt> {
        let folder = &self.folders[i];
        let space = self.store.space(folder.area);
        let known = space.known()?.ok_or(Halt::Folder(Stop::NotAdopted))?;
        let root = folder.disk.root().map_err(|e| Halt::Folder(Stop::Failed(e.kind())))?;
        let health = gate::health(root, known);
        if health == Health::Empty {
            let off = space.off()?;
            if !off.is_empty()
                && let Some(server) = self.remote.state(folder.area).map_err(|e| Halt::Round(Stop::Failed(e.kind())))?
                && !off::remains(&server, &space.rows()?, &off)
            {
                return Ok(Health::Good);
            }
        }
        Ok(health)
    }

    /// 控えを進める前に、印を1つ先にする
    pub(crate) fn advance(&mut self, i: usize) -> Result<(), Halt> {
        let folder = &self.folders[i];
        let space = self.store.space(folder.area);
        let known = space.folder()?.ok_or(Halt::Folder(Stop::NotAdopted))?;
        let mut journal = space.journal();
        let mut writer = Writer { disk: &folder.disk, journal: &mut journal, bin: &self.bin };
        match writer.mark(known.terminal, known.count.wrapping_add(1)) {
            Ok(Marked::Written) => {}
            Ok(Marked::Other(_)) => return Err(Halt::Folder(Stop::OtherTerminal)),
            Err(e) => return Err(halt(e)),
        }
        space.advance()?;
        Ok(())
    }

    /// 見てよいフォルダかを確認し、残った続きをして、控えと一覧を読む
    fn view(&mut self, i: usize, now: i64) -> Result<View, Halt> {
        let health = self.health(i)?;
        match health {
            Health::Good | Health::Rewound => {}
            Health::Missing => return Err(Halt::Folder(Stop::Missing)),
            Health::Replaced => return Err(Halt::Folder(Stop::Replaced)),
            Health::Empty => return Err(Halt::Folder(Stop::Empty)),
        }
        if !self.folders[i].recovered {
            self.recover(i, now)?;
        }
        let area = self.folders[i].area;
        if health == Health::Rewound {
            self.store.space(area).clear()?;
            self.advance(i)?;
        }
        let folder = &mut self.folders[i];
        let mut scan = folder.disk.scan().map_err(|e| Halt::Folder(Stop::Failed(e.kind())))?;
        // 読んだハッシュは、同じ姿のものがある分だけ残す。表を作り直すと、件の数の表が2つ並ぶ
        let mut kept = HashSet::new();
        for entry in scan.iter_mut().filter(|e| e.sort == Sort::File) {
            if let Some(&(_, hash)) = folder.hashes.get(&entry.stat.ino).filter(|(stat, _)| *stat == entry.stat) {
                entry.hash = Some(hash);
                kept.insert(entry.stat.ino);
            }
        }
        keep_hashes(&mut folder.hashes, &kept);
        Ok(View { rows: self.store.space(area).rows()?, scan })
    }

    fn notes(&self, i: usize, view: &View, plan: &Plan, server: &Server, report: &mut Report) {
        use eisdrive::plan::Note as N;
        let area = self.folders[i].area;
        let entry = |e: usize| crate::act::entry_path(&view.scan, e).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let item = |id: &Id| match plan.item.iter().position(|x| x.as_ref() == Some(id)) {
            Some(e) => entry(e),
            None => server.get(id).and_then(|t| t.as_live()).map(|l| l.node.name.clone()).unwrap_or_default(),
        };
        for note in &plan.notes {
            let (path, why) = match note {
                N::NotSent(e) => (entry(*e), Why::NotSent),
                N::Full(e) => (entry(*e), Why::Full),
                N::Nearly => (String::new(), Why::Nearly),
                N::TooLong(id) => (item(id), Why::TooLong),
                N::Blocked(id) => (item(id), Why::Blocked),
                N::NoBody(id) => (item(id), Why::NoBody),
                N::Fighting(id) => (item(id), Why::Fighting),
                N::Unreadable(id) => (item(id), Why::Unreadable),
                N::Spent(id) => (item(id), Why::Spent),
                N::Vanished(id) => (item(id), Why::Vanished),
            };
            report.notes.push(Note { area, path, why });
        }
    }
}

/// `kept` にある番号の分だけ残す。件が大きく減ったときは、表の空きも返す。
/// ふつうの増え方では空きがここまで余らないので、毎回の作り直しにはならない
fn keep_hashes(hashes: &mut HashMap<u64, (Stat, Hash)>, kept: &HashSet<u64>) {
    hashes.retain(|ino, _| kept.contains(ino));
    if hashes.capacity() > hashes.len() * 4 + 64 {
        hashes.shrink_to_fit();
    }
}

pub(crate) fn halt(e: io::Error) -> Halt {
    match Fail::from(e) {
        Fail::One(kind) => Halt::Folder(Stop::Failed(kind)),
        Fail::Halt(halt) => halt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_give_back_room_after_most_files_are_gone() {
        let mut hashes: HashMap<u64, (Stat, Hash)> = (0..10_000).map(|n| (n, (Stat::default(), [n as u8; 32]))).collect();
        keep_hashes(&mut hashes, &(0..10).collect());
        assert!(hashes.capacity() <= 10 * 4 + 64);
        assert_eq!(hashes.len(), 10);
        assert!((0..10).all(|n| hashes[&n] == (Stat::default(), [n as u8; 32])));
    }
}

//! 回す所。1つのスレッドで [`Link`] と [`Engine`] を持ち、合図があるか、決めた時刻まで眠って、見直す。

use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use eiscloud_client::outside::{clock, entropy};
use eisdrive::Hash;
use eisdrive::gate::{Answer, Limits, Question};
use eisdrive::name::Os;
use eisdrive::plan::Settings;
use eisdrive::ports::{Ask, Bin};
use eisdrive::state::{Blob, Server};
use eisdrive::tree::Place;
use eisdrive_disk::local::LocalDisk;
use eisdrive_link::{Area, Fetched, Link, Outcome, Remote};
use eisdrive_menu::{Reason, Status};
use eisdrive_store::Store;
use eisdrive_sync::{Engine, Note, State, Why};

use crate::Connector;
use crate::pace::{self, Rest, Times, Waiting};
use crate::pause::{is_paused, set_paused};
use crate::setup::{self, Config, registered_to_other};
use crate::status::{Facts, sending, status};

/// 「家族」の件の上限（2万）から、答えの件の分を空ける
const FAMILY_MOST: usize = 19_500;

pub struct Options {
    /// 使い始めるとき（[`crate::setup`]）と同じ、データのフォルダ
    pub data: PathBuf,
    pub connect: Connector,
    /// 見直しに渡す、壁の時計（ミリ秒）
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// この端末の時刻と UTC の差（ミリ秒）
    pub offset: i64,
    /// サーバーを見に行く間隔（ミリ秒）
    pub every: u64,
    /// これより前に変わったファイルを、書き終えたとみなす（ミリ秒）
    pub quiet: i64,
    /// 合図のあと、もう一度確認するまで。消したのを送る前に待つ時間（30秒）より長くする
    pub confirm: i64,
    /// 失敗がこれだけ続いたら「つながりません」
    pub offline_after: i64,
    /// 通信が止まったときに、作り直すまでの間。はじめと上限
    pub retry: (i64, i64),
    pub times: Times,
}
impl Options {
    pub fn new(data: PathBuf) -> Options {
        Options {
            data,
            connect: crate::connector(),
            clock: Arc::new(clock),
            offset: 0,
            every: 30_000,
            quiet: 2000,
            confirm: 35_000,
            offline_after: 30_000,
            retry: (60_000, 3_600_000),
            times: Times::default(),
        }
    }
}

/// 様子を見せる口。`run` のスレッドから呼ぶ
pub trait Front {
    /// 変わったときだけ呼ぶ
    fn status(&self, status: Status);
    /// 見直しのたびに呼ぶ。道の名前が入るので、ログにも標準出力にも出さない
    fn looked(&self, notes: &[Note]);
}

/// 中身のない合図。写しを、フォルダの見張りや画面に渡す
#[derive(Clone, Default)]
pub struct Signals(Arc<Shared>);

#[derive(Default)]
struct Shared {
    inner: Mutex<Inner>,
    stopped: Condvar,
}

#[derive(Default)]
struct Inner {
    folder: bool,
    answer: bool,
    quit: bool,
    /// 本人が最後に押したほう。止めるなら true。まだ取り込んでいなければ Some
    pause: Option<bool>,
    /// 答えが届いてから、まだ見直していない
    unapplied: bool,
    waker: Option<SyncSender<()>>,
}

impl Signals {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn ring(&self, set: impl FnOnce(&mut Inner)) {
        let mut inner = self.inner();
        set(&mut inner);
        if let Some(waker) = &inner.waker {
            // たまっている合図があれば、それで足りる
            let _ = waker.try_send(());
        }
        self.0.stopped.notify_all();
    }
    pub fn folder_changed(&self) {
        self.ring(|i| i.folder = true);
    }
    /// 本人が答えた。答えは [`Ask::answers`] で返す
    pub fn answered(&self) {
        self.ring(|i| (i.answer, i.unapplied) = (true, true));
    }
    /// 本人が「一時停止」を押した。[`run`] は、いまの見直しを終えてから片づける
    pub fn pause(&self) {
        self.ring(|i| i.pause = Some(true));
    }
    /// 本人が「再開」を押した
    pub fn resume(&self) {
        self.ring(|i| i.pause = Some(false));
    }
    pub fn quit(&self) {
        self.ring(|i| i.quit = true);
    }

    fn quitting(&self) -> bool {
        self.inner().quit
    }
    fn take_pause(&self) -> Option<bool> {
        self.inner().pause.take()
    }
    /// 止める前の分。答えを渡す見直しがまだなら、止める頼みは残しておく
    fn take_pause_when_applied(&self) -> Option<bool> {
        let mut inner = self.inner();
        if inner.pause == Some(true) && inner.unapplied {
            return None;
        }
        inner.pause.take()
    }
    /// 止める頼みが、答えを渡す見直しを待っている
    fn pause_waits(&self) -> bool {
        let inner = self.inner();
        inner.pause == Some(true) && inner.unapplied
    }
    /// 見直しの回に入る。ここから後に届く答えは、次の回で
    fn looking(&self) {
        self.inner().unapplied = false;
    }
    /// 止めている間の眠り。終了か、本人が押すまで
    fn stay(&self) {
        let inner = self.inner();
        drop(self.0.stopped.wait_while(inner, |i| !i.quit && i.pause.is_none()));
    }
    /// (フォルダ, 急ぐ)
    fn take(&self) -> (bool, bool) {
        let mut inner = self.inner();
        (std::mem::take(&mut inner.folder), std::mem::take(&mut inner.answer) || inner.quit)
    }
    /// 通信がない間の眠り。終了か、本人が押したら、すぐ起きる
    fn sleep(&self, ms: i64) {
        let inner = self.inner();
        let time = Duration::from_millis(ms.max(0).unsigned_abs());
        drop(self.0.stopped.wait_timeout_while(inner, time, |i| !i.quit && i.pause.is_none()));
    }
}

/// 作り直しても、呼ぶ側の口は同じものを使う
struct Lent<T>(Rc<T>);
impl<B: Bin> Bin for Lent<B> {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        self.0.put(path)
    }
}
impl<A: Ask> Ask for Lent<A> {
    fn show(&self, questions: &[&Question]) {
        self.0.show(questions);
    }
    fn answers(&self) -> Vec<(u64, Answer)> {
        self.0.answers()
    }
}

/// 見直しに渡した [`Link`] を、ここからも見る
struct Watched {
    link: Rc<RefCell<Link>>,
    /// この回に、受け取りの途中のものがあった
    busy: Rc<Cell<bool>>,
}
impl Remote for Watched {
    fn state(&mut self, area: Area) -> io::Result<Option<Server>> {
        self.link.borrow_mut().state(area)
    }
    fn version(&mut self, area: Area, id: &str) -> io::Result<Option<String>> {
        self.link.borrow_mut().version(area, id)
    }
    fn spool(&mut self, area: Area) -> io::Result<PathBuf> {
        self.link.borrow_mut().spool(area)
    }
    fn upload(&mut self, area: Area, copy: &Path, hash: Hash, size: u64) -> io::Result<String> {
        self.link.borrow_mut().upload(area, copy, hash, size)
    }
    fn put(&mut self, area: Area, id: &str, data: &str, file: Option<&Blob>, ver: Option<&str>) -> io::Result<bool> {
        self.link.borrow_mut().put(area, id, data, file, ver)
    }
    fn delete(&mut self, area: Area, id: &str, ver: &str, mark: &str) -> io::Result<bool> {
        self.link.borrow_mut().delete(area, id, ver, mark)
    }
    fn fetch(&mut self, area: Area, id: &str, blob: &Blob) -> io::Result<Fetched> {
        let fetched = self.link.borrow_mut().fetch(area, id, blob)?;
        if fetched == Fetched::Busy {
            self.busy.set(true);
        }
        Ok(fetched)
    }
    fn release(&mut self, area: Area, path: &Path) -> io::Result<()> {
        self.link.borrow_mut().release(area, path)
    }
}

type Running<B, A> = Engine<LocalDisk, Lent<B>, Watched, Lent<A>>;

/// 上から順に片づく。[`Engine`]、[`Link`] の順
struct Session<B: Bin, A: Ask> {
    /// フォルダが開けなければ None。片方だけでは見直さない（移したものを、消したと読む）
    engine: Option<Running<B, A>>,
    link: Rc<RefCell<Link>>,
    busy: Rc<Cell<bool>>,
}

fn link(config: &Config, options: &Options) -> io::Result<Link> {
    let settings = eisdrive_link::Config { data: options.data.join("cloud"), groups: config.groups(), every: options.every };
    let (connect, url) = (options.connect.clone(), config.url.clone());
    Link::open(settings, Box::new(move || connect(&url)))
}

/// Err は、手元の記録が開けない
fn engine<B: Bin, A: Ask>(
    config: &Config,
    options: &Options,
    bin: &Rc<B>,
    ask: &Rc<A>,
    link: &Rc<RefCell<Link>>,
    busy: &Rc<Cell<bool>>,
) -> Result<Option<Running<B, A>>, Reason> {
    let mut disks = Vec::new();
    for (area, folder) in config.folders() {
        let Ok(mut disk) = LocalDisk::open(&folder) else { return Ok(None) };
        disk.quiet = options.quiet;
        disks.push((area, folder, disk));
    }
    let store = Store::open(&options.data.join("state")).map_err(|_| Reason::Records)?;
    let random = Box::new(|| {
        let mut bytes = [0; 16];
        entropy(&mut bytes);
        bytes
    });
    let remote = Watched { link: link.clone(), busy: busy.clone() };
    let mut engine = Engine::new(store, Lent(bin.clone()), remote, Lent(ask.clone()), random);
    let (os, longest) = if cfg!(target_os = "macos") { (Os::Mac, 1024) } else { (Os::Linux, 4096) };
    for (area, folder, disk) in disks {
        let place = Place { os, root: folder.as_os_str().len(), path: longest };
        let settings = Settings {
            place,
            limits: Limits::default(),
            offset: options.offset,
            most: (area == Area::Family).then_some(FAMILY_MOST),
            large: 20 << 20,
            large_wait: 600_000,
        };
        engine.add(area, disk, settings);
    }
    Ok(Some(engine))
}

/// 見直しの結果のうち、様子を決めるのに使う分
#[derive(Default)]
struct Seen {
    folders: Vec<(Area, State)>,
    unsynced: usize,
    done: usize,
    waiting: bool,
}

/// 終了の合図があるまで回す。いまの見直し1回が終わるのを待って、片づけて戻る。
/// 通信用のスレッドが止まったら、間を延ばしながら作り直す。
/// 本人が止めている間は、[`Link`] も [`Engine`] も持たない。再開は、開き直しと同じ道で作り直す
pub fn run<B: Bin, A: Ask, F: Front>(config: &Config, options: &Options, signals: &Signals, bin: B, ask: A, front: &F) {
    let (bin, ask) = (Rc::new(bin), Rc::new(ask));
    let mut shown = None;
    let start = Instant::now();
    let mono = move || i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX);
    let mut delay = options.retry.0;
    let mut paused = is_paused(&options.data);
    while !signals.quitting() {
        if let Some(want) = signals.take_pause()
            && want != paused
        {
            paused = set_paused(&options.data, want);
            if !paused {
                // 見直すまで、「一時停止中」のままにしない
                show(&mut shown, front, Status::Checking);
                delay = options.retry.0;
            }
        }
        if paused {
            show(&mut shown, front, Status::Paused);
            signals.stay();
            continue;
        }
        let began = mono();
        let checked = registered_to_other(config, &options.data, &options.connect);
        let reason = match checked.map(|other| (!other).then(|| link(config, options))) {
            // 使い始めた人と違う登録では、同期も送信も始めない
            Ok(None) => Some(Reason::Unregistered),
            Ok(Some(Ok(link))) => {
                signals.inner().waker = Some(link.waker());
                let session = Session { engine: None, link: Rc::new(RefCell::new(link)), busy: Rc::default() };
                let ended = serve(session, config, options, signals, &bin, &ask, front, &mut shown, &mono);
                signals.inner().waker = None;
                match ended {
                    Ended::Quit => None,
                    // 片づけは、`serve` を出たところで済んでいる
                    Ended::Paused => {
                        paused = true;
                        continue;
                    }
                    Ended::Rebuild(reason) => Some(reason),
                }
            }
            Ok(Some(Err(e))) if e.kind() == io::ErrorKind::StorageFull => Some(Reason::DiskFull),
            Err(setup::Error::Io(io::ErrorKind::StorageFull)) => Some(Reason::DiskFull),
            Ok(Some(Err(_))) | Err(_) => Some(Reason::Restarting),
        };
        let Some(reason) = reason else { break };
        show(&mut shown, front, Status::Stopped(reason));
        // 長く動いたあとなら、はじめの間から
        if mono() - began > options.retry.1 {
            delay = options.retry.0;
        }
        signals.sleep(delay);
        delay = delay.saturating_mul(2).min(options.retry.1);
    }
}

/// [`serve`] を出る理由
enum Ended {
    Quit,
    /// 本人が止めた。止めた印は書いてある
    Paused,
    Rebuild(Reason),
}

/// `session` は、戻るときに片づく
#[allow(clippy::too_many_arguments)]
fn serve<B: Bin, A: Ask, F: Front>(
    mut session: Session<B, A>,
    config: &Config,
    options: &Options,
    signals: &Signals,
    bin: &Rc<B>,
    ask: &Rc<A>,
    front: &F,
    shown: &mut Option<Status>,
    mono: &impl Fn() -> i64,
) -> Ended {
    let expected = config.folders().len();
    let mut waiting = Waiting::default();
    let mut seen = Seen::default();
    // 書き終えたとみなせる時刻と、もう一度確認する時刻
    let (mut quiet_at, mut confirm_at): (Option<i64>, Option<i64>) = (None, None);
    let mut failing: Option<i64> = None;
    let mut rest = Rest::default();
    // はじめの回も、確認し終えるまでは「同期済み」にしない
    let mut changed = true;
    loop {
        if signals.quitting() {
            return Ended::Quit;
        }
        // 書けなければ、止めない（見せている様子も、動いているまま）
        if signals.take_pause_when_applied() == Some(true) && set_paused(&options.data, true) {
            return Ended::Paused;
        }
        let now = mono();
        if std::mem::take(&mut changed) {
            quiet_at = Some(now + options.quiet + options.times.gather);
            confirm_at = Some(now + options.confirm);
        }
        let outcome = match session.link.borrow().outcome() {
            Ok(outcome) => outcome,
            Err(_) => return Ended::Rebuild(Reason::Restarting),
        };
        match outcome {
            Some(Outcome::Offline | Outcome::Error) => failing = failing.or(Some(now)),
            _ => failing = None,
        }
        let offline_at = failing.map(|since| since + options.offline_after).filter(|&at| waiting.last.is_none_or(|(end, _)| end < at));
        let at = [waiting.at, quiet_at, confirm_at, offline_at].into_iter().flatten().min();
        let wait = pace::wait(&options.times, now, &Waiting { at, ..waiting });
        // 止める前に、押された答えを渡す見直しは、待たずにする
        if wait != Some(0) && !signals.pause_waits() {
            let resting = rest.wait(now);
            if resting == Some(0) {
                release(&mut session);
                rest.released();
                continue;
            }
            // 控えを捨てるために起きるだけで、見直しは増やさない
            let wait = [wait, resting].into_iter().flatten().min();
            let link = session.link.borrow();
            let rang = match wait {
                Some(ms) => link.changes().recv_timeout(Duration::from_millis(ms.unsigned_abs())),
                None => link.changes().recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match rang {
                // 通信の合図でも、見直すまで「同期済み」のままにしない
                Ok(()) => {
                    changed |= heard(signals, mono(), &mut waiting);
                    rest.stirred();
                    if *shown == Some(Status::Synced) {
                        show(shown, front, Status::Checking);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ended::Rebuild(Reason::Restarting),
            }
            continue;
        }

        // 登録が外れたら、フォルダには触らない
        let removed = outcome == Some(Outcome::Unregistered);
        if session.engine.is_none() && !removed {
            match engine(config, options, bin, ask, &session.link, &session.busy) {
                Ok(engine) => session.engine = engine,
                Err(reason) => return Ended::Rebuild(reason),
            }
        }
        // 見ている間に届いた合図は、次の回で
        let began = mono();
        session.busy.set(false);
        signals.looking();
        let looked = session.engine.as_mut().filter(|_| !removed).map(|engine| {
            let report = engine.look((options.clock)());
            front.looked(&report.notes);
            let seen = Seen { folders: report.folders, unsynced: unsynced(&report.notes), done: report.done, waiting: report.waiting };
            (seen, report.next)
        });
        let ended = mono();
        waiting = after_look(&mut seen, looked, ended, ended - began);
        quiet_at = quiet_at.filter(|&at| at > began);
        if seen.done == 0 {
            confirm_at = confirm_at.filter(|&at| at > began);
        } else {
            confirm_at = confirm_at.map(|at| at.max(ended + options.times.gather));
        }

        let link = session.link.borrow();
        let (Ok(outcome), pending, held, full) = (link.outcome(), link.pending(), link.held(), link.full()) else {
            return Ended::Rebuild(Reason::Restarting);
        };
        let held: Option<Vec<_>> = held.ok().map(|held| held.iter().map(|s| (s.reason, s.kept)).collect());
        let facts = Facts {
            outcome,
            unreachable: failing.is_some_and(|since| ended - since >= options.offline_after),
            folders: &seen.folders,
            expected,
            pending: pending.ok(),
            held: held.as_deref(),
            full: full.ok(),
            unsynced: seen.unsynced,
            done: seen.done,
            waiting: seen.waiting,
            // あとの確認（`confirm_at`）は入れない。そこまで待つものは `waiting` に、
            // 本人に聞いている分はメニューの「答えを待っています」に出る
            settling: session.busy.get() || quiet_at.is_some(),
        };
        let mut now = if session.engine.is_none() && outcome != Some(Outcome::Unregistered) {
            Status::Stopped(Reason::FolderMissing)
        } else {
            status(&facts)
        };
        // 止まっている様子でも、することがなければ捨てる。失敗のやり直しなど、先の予定を待っている分は数えない
        // （いつまでも待つことがある）
        let calm = seen.done == 0 && !facts.settling && confirm_at.is_none() && !sending(&facts);
        rest.looked(&options.times, mono(), calm);
        // 見ている間に合図が届いていれば、まだ確認していないことがある。合図の分は、次の回で見る
        match link.changes().try_recv() {
            Ok(()) => {
                changed |= heard(signals, mono(), &mut waiting);
                rest.stirred();
                if now == Status::Synced {
                    now = Status::Checking;
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return Ended::Rebuild(Reason::Restarting),
        }
        show(shown, front, now);
    }
}

/// 手元の記録が読むためにためた控えを捨てる。できなくても、同期には関わりがないので、何もしない
fn release<B: Bin, A: Ask>(session: &mut Session<B, A>) {
    if let Some(engine) = &session.engine {
        engine.release_memory();
    }
    // 通信用のスレッドが止まっていれば、ほかの口で分かる
    let _ = session.link.borrow().release_memory();
}

/// 見直しの回の結果を取り込んで、次の待ち方を決める。`looked` は、結果と次に見るまでの間。
/// 見直しを飛ばした回（None）は、何もしていない。前の回の数を残すと、起き続ける
fn after_look(seen: &mut Seen, looked: Option<(Seen, i64)>, ended: i64, took: i64) -> Waiting {
    let next = match looked {
        Some((now, next)) => {
            *seen = now;
            next
        }
        None => {
            seen.done = 0;
            60_000
        }
    };
    // 何かしたなら、続きがあるかもしれない
    let signals = (seen.done > 0).then_some((ended, ended));
    Waiting { urgent: false, signals, last: Some((ended, took)), at: Some(ended + next) }
}

/// 届いた合図を取り込む。確認し直すもの（フォルダの変化と、本人の答え）があれば true
fn heard(signals: &Signals, now: i64, waiting: &mut Waiting) -> bool {
    let (folder, urgent) = signals.take();
    let first = waiting.signals.map_or(now, |s| s.0);
    waiting.signals = Some((first, now));
    waiting.urgent |= urgent;
    folder || urgent
}

/// 変わったときだけ見せる
fn show<F: Front>(shown: &mut Option<Status>, front: &F, now: Status) {
    if *shown != Some(now) {
        *shown = Some(now);
        front.status(now);
    }
}

/// `Nearly` は、上限に近いという知らせで、そろってはいる
fn unsynced(notes: &[Note]) -> usize {
    notes.iter().filter(|n| n.why != Why::Nearly).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 見直しを飛ばした回は_続けて起きない() {
        let times = Times::default();
        let mut seen = Seen::default();
        let did = Seen { done: 2, ..Seen::default() };
        let waiting = after_look(&mut seen, Some((did, 1000)), 5000, 0);
        assert_eq!(pace::wait(&times, 5000, &waiting), Some(times.gather), "続きを見る");
        // 直後に登録が外れた
        for ended in [6000, 66_000] {
            let waiting = after_look(&mut seen, None, ended, 0);
            assert_eq!(seen.done, 0);
            assert_eq!(pace::wait(&times, ended, &waiting), Some(60_000));
        }
    }
}

//! 見張り。「この場所を見直せ」という合図だけを出す。何が起きたかは、決めず、渡さない。

use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::BTreeSet;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

/// ためる場所の数。超えたら `All` にする
pub const MOST_PLACES: usize = 256;
/// 寝て起きたかと、フォルダが替わったかを見る間
const EVERY: Duration = Duration::from_secs(30);
/// 見る間の下限と上限。0 だと休まず回り、大きすぎると次の時刻があふれる
const SHORTEST: Duration = Duration::from_millis(10);
const LONGEST: Duration = Duration::from_secs(60 * 60);
/// 2つの時計の進み方が、これより大きくずれたら、寝ていたとみなす
const SLEPT: Duration = Duration::from_secs(5);

/// 見直すところ。
///
/// 道は、そろえるフォルダからの相対。通知にあった綴りのままで、実際の名前と、
/// 大文字小文字や濁点の表し方が違うことがある（消したときは、消すのに使った綴りが来る）。
/// もうない道も入る。`.eisdrive/` の中も、そのまま入る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    /// 全部を見直す
    All,
    /// 入っている道を見直す。**空でない道は、下まで全部**。空の道は、そろえるフォルダの直下の一覧だけ
    /// （直下のフォルダに下まで見るものがあれば、その道も一緒に入る）
    Under(BTreeSet<PathBuf>),
}

struct Shared {
    pending: Mutex<Option<Look>>,
    wake: Box<dyn Fn() + Send + Sync>,
    stop: AtomicBool,
    /// `wake` が panic したので、見回りで呼び直す
    panicked: AtomicBool,
}

impl Shared {
    /// 合図をためる。たまっていなかったときだけ、起こす
    fn add(&self, change: impl FnOnce(&mut Look)) {
        let was_empty = {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            let was_empty = pending.is_none();
            change(pending.get_or_insert_with(|| Look::Under(BTreeSet::new())));
            was_empty
        };
        if was_empty {
            self.ring();
        }
    }

    /// 起こす。`wake` が panic しても、呼んだスレッドは続ける
    fn ring(&self) {
        if !self.stop.load(Ordering::Acquire) && catch_unwind(AssertUnwindSafe(|| (self.wake)())).is_err() {
            self.panicked.store(true, Ordering::Release);
        }
    }

    /// 前の `wake` が panic して、合図がまだ残っていれば、もう一度だけ起こす。
    /// 残っていると、次の合図では起こさないため
    fn ring_again(&self) {
        if self.panicked.swap(false, Ordering::AcqRel) && self.pending.lock().unwrap_or_else(PoisonError::into_inner).is_some() {
            self.ring();
        }
    }

    fn all(&self) {
        self.add(|look| *look = Look::All);
    }
}

fn insert(look: &mut Look, place: &Path) {
    if let Look::Under(places) = look
        && !places.contains(place)
    {
        if places.len() < MOST_PLACES {
            places.insert(place.to_path_buf());
        } else {
            *look = Look::All;
        }
    }
}

/// 通知の1つを、合図にする。`root` は、本当の道。そろえるフォルダ自身を見直すなら true
fn heard(shared: &Shared, root: &Path, event: notify::Result<Event>) -> bool {
    let event = match event {
        Ok(event) if !event.need_rescan() && !event.paths.is_empty() => event,
        _ => {
            shared.all();
            return true;
        }
    };
    let mut places = Vec::with_capacity(event.paths.len());
    for path in &event.paths {
        match path.strip_prefix(root) {
            Ok(inside) if !inside.as_os_str().is_empty() => places.push((path, inside)),
            _ => {
                shared.all();
                return true;
            }
        }
    }
    shared.add(|look| {
        for (path, inside) in places {
            if *look == Look::All {
                return;
            }
            insert(look, inside.parent().unwrap_or(Path::new("")));
            // フォルダごと動かすと、通知はそのフォルダの分しか来ない
            if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
                insert(look, inside);
            }
        }
    });
    false
}

/// ディスクの番号とファイルの番号。フォルダがなければ None
fn identity(root: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(root).ok()?;
    meta.is_dir().then(|| (meta.dev(), meta.ino()))
}

/// 前に見たときから、壁の時計と、寝ている間は進まない時計の進み方が、5秒より多くずれたか。
/// 時計を合わせ直しただけでも true になる
pub fn jumped(before: (SystemTime, Instant), now: (SystemTime, Instant)) -> bool {
    let awake = now.1.saturating_duration_since(before.1);
    match now.0.duration_since(before.0) {
        Ok(wall) => wall.abs_diff(awake) > SLEPT,
        Err(back) => back.duration().saturating_add(awake) > SLEPT,
    }
}

fn bounded(every: Duration) -> Duration {
    every.clamp(SHORTEST, LONGEST)
}

struct Keeper {
    root: PathBuf,
    shared: Arc<Shared>,
    poke: SyncSender<()>,
    seen: Option<(u64, u64)>,
    watcher: Option<RecommendedWatcher>,
}

impl Keeper {
    fn watch(&self) -> notify::Result<RecommendedWatcher> {
        let real = std::fs::canonicalize(&self.root)?;
        let shared = self.shared.clone();
        let poke = self.poke.clone();
        let base = real.clone();
        let mut watcher = RecommendedWatcher::new(
            move |event| {
                if heard(&shared, &base, event) {
                    // そろえるフォルダが替わったかもしれないので、すぐ見る。前の頼みが残っていれば、それで足りる
                    let _ = poke.try_send(());
                }
            },
            Config::default(),
        )?;
        watcher.watch(&real, RecursiveMode::Recursive)?;
        Ok(watcher)
    }

    /// フォルダが替わっていたら、見張りを張り直して `All` を出す。
    /// フォルダがあるのに見張れない間は、毎回 `All` を出す
    fn check(&mut self) {
        let now = identity(&self.root);
        if now != self.seen {
            self.seen = now;
            self.watcher = None;
            if now.is_none() {
                self.shared.all();
                return;
            }
        }
        if now.is_some() && self.watcher.is_none() {
            // 張ってから合図を出す。逆だと、間の変化を見落とす
            self.watcher = self.watch().ok();
            self.shared.all();
        }
    }

    fn run(mut self, poked: Receiver<()>, every: Duration) {
        let mut before = (SystemTime::now(), Instant::now());
        let mut next = before.1 + every;
        loop {
            let wait = next.saturating_duration_since(Instant::now());
            let timed_out = matches!(poked.recv_timeout(wait), Err(RecvTimeoutError::Timeout));
            if self.shared.stop.load(Ordering::Acquire) {
                return;
            }
            // 通知が続いても、時計は間を空けて見る
            if timed_out || Instant::now() >= next {
                let now = (SystemTime::now(), Instant::now());
                if jumped(before, now) {
                    self.shared.all();
                }
                before = now;
                next = now.1 + every;
            }
            // `check` より先に。逆だと、`check` の中で panic した分を、すぐに呼び直す
            self.shared.ring_again();
            self.check();
        }
    }
}

/// フォルダの見張り。捨てると、見張りもスレッドも終わる
pub struct Watch {
    shared: Arc<Shared>,
    poke: SyncSender<()>,
    keeper: Option<JoinHandle<()>>,
}

impl Watch {
    /// `root` を見張る。はじめに `All` がたまる。`root` がなくてもよく、現れたら見張る。
    ///
    /// `wake` は、たまっていなかった合図がたまったときに呼ぶ。起きた側は [`Watch::take`] する。
    /// 見張りのスレッド（はじめの1回は、この関数の中）から呼ぶので、すぐ返ること。
    /// `wake` の中で `Watch` を捨てない（止まらなくなる）。
    /// `wake` が panic しても見張りは続き、合図が残っていれば、次の見回りで呼び直す。
    ///
    /// エラーになるのは、道が空のときと、スレッドを作れないときだけ。
    pub fn start(root: &Path, wake: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        Self::start_every(root, EVERY, wake)
    }

    /// フォルダと時計を見る間を決めて始める。ふつうは [`Watch::start`] の30秒を使う。
    /// 間は、10ミリ秒から1時間の中に丸める
    pub fn start_every(root: &Path, every: Duration, wake: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            pending: Mutex::new(None),
            wake: Box::new(wake),
            stop: AtomicBool::new(false),
            panicked: AtomicBool::new(false),
        });
        let every = bounded(every);
        let (poke, poked) = sync_channel(1);
        let mut keeper = Keeper { root: std::path::absolute(root)?, shared: shared.clone(), poke: poke.clone(), seen: None, watcher: None };
        keeper.check();
        shared.all();
        let keeper = thread::Builder::new().name("eisdrive watch".into()).spawn(move || keeper.run(poked, every))?;
        Ok(Self { shared, poke, keeper: Some(keeper) })
    }

    /// たまった合図をまとめて受け取り、空にする
    pub fn take(&self) -> Option<Look> {
        self.shared.pending.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        // いっぱいなら、残っている分で起きて、`stop` を見る
        let _ = self.poke.try_send(());
        if let Some(keeper) = self.keeper.take() {
            let _ = keeper.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interval_is_kept_in_range() {
        assert_eq!(bounded(Duration::ZERO), SHORTEST);
        assert_eq!(bounded(EVERY), EVERY);
        assert_eq!(bounded(Duration::MAX), LONGEST);
    }
}

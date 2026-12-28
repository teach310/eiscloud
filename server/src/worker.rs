//! データベースを使う仕事を、1本のスレッドで順番にする。
//! HTTP の側は待つ間もほかの接続を受けられるので、時間のかかる仕事や大きな転送が、受け付けを止めない。
//!
//! 順番は、人ごとに1つずつ回す。1人が重い仕事をいくつ並べても、ほかの人が待つのは、いまの1つと、並んでいる人の数だけ。
//! 頼んだ側がいなくなったら、まだ始めていない仕事は列から抜く。だから、列の長さは、つながっている接続の数を超えない

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::{Builder, JoinHandle};

use tokio::runtime::Handle;
use tokio::sync::oneshot;

use crate::db::Result;

type Job<S> = Box<dyn FnOnce(&mut S) + Send>;

/// 仕事が失敗した。kind は、ログに書いてよい種類だけ
pub struct Failed(pub String);

/// だれの仕事か。順番は、この単位で回す
#[derive(Clone, PartialEq, Eq)]
pub enum Lane {
    /// 片づけなど、サーバー自身の仕事
    Own,
    /// まだ登録のない相手
    New,
    Person(String),
}

/// 1人分の列。仕事には、抜くときに見分ける番号を付ける
type Jobs<S> = VecDeque<(u64, Job<S>)>;
struct Queue<S> {
    /// 仕事を待っている列。先頭の列から1つ取り、残りがあれば、その列を後ろへ回す。空の列は置かない
    lanes: VecDeque<(Lane, Jobs<S>)>,
    next: u64,
    closed: bool,
}
impl<S> Queue<S> {
    fn push(&mut self, lane: Lane, job: Job<S>) -> u64 {
        self.next += 1;
        let job = (self.next, job);
        match self.lanes.iter_mut().find(|(who, _)| *who == lane) {
            Some((_, jobs)) => jobs.push_back(job),
            None => self.lanes.push_back((lane, VecDeque::from([job]))),
        }
        self.next
    }
    fn pop(&mut self) -> Option<Job<S>> {
        let (lane, mut jobs) = self.lanes.pop_front()?;
        let job = jobs.pop_front();
        if !jobs.is_empty() {
            self.lanes.push_back((lane, jobs));
        }
        job.map(|(_, job)| job)
    }
    fn remove(&mut self, id: u64) -> Option<Job<S>> {
        let (lane, at) = self.lanes.iter().enumerate().find_map(|(n, (_, jobs))| Some((n, jobs.iter().position(|(i, _)| *i == id)?)))?;
        let jobs = &mut self.lanes[lane].1;
        let job = jobs.remove(at);
        if jobs.is_empty() {
            self.lanes.remove(lane);
        }
        job.map(|(_, job)| job)
    }
}
struct Shared<S> {
    queue: Mutex<Queue<S>>,
    ready: Condvar,
}
impl<S> Shared<S> {
    fn lock(&self) -> MutexGuard<'_, Queue<S>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// 次の仕事。閉じて、残りもなければ None
    fn wait(&self) -> Option<Job<S>> {
        let mut queue = self.lock();
        loop {
            if let Some(job) = queue.pop() {
                return Some(job);
            }
            if queue.closed {
                return None;
            }
            queue = self.ready.wait(queue).unwrap_or_else(PoisonError::into_inner);
        }
    }
}
/// 列に並んでいる仕事。頼んだ側が捨てると、まだ始めていなければ列から抜く。始めていれば、終わりまでする
struct Ticket<'a, S>(&'a Shared<S>, u64);
impl<S> Drop for Ticket<'_, S> {
    fn drop(&mut self) {
        // 本文など、仕事が持っているものは、列を放してから捨てる
        let job = self.0.lock().remove(self.1);
        drop(job);
    }
}

/// S は、仕事が使うもの。1本のスレッドだけがさわる
pub struct Worker<S>(Arc<Shared<S>>);
impl<S> Drop for Worker<S> {
    fn drop(&mut self) {
        self.0.lock().closed = true;
        self.0.ready.notify_one();
    }
}

impl<S: 'static> Worker<S> {
    /// open が成功してから返る
    pub fn start(name: &str, open: impl FnOnce() -> Result<S> + Send + 'static) -> std::io::Result<(Result<Worker<S>>, JoinHandle<()>)> {
        let queue = Queue { lanes: VecDeque::new(), next: 0, closed: false };
        let shared = Arc::new(Shared { queue: Mutex::new(queue), ready: Condvar::new() });
        let (opened, wait) = mpsc::channel();
        let inbox = shared.clone();
        let thread = Builder::new().name(name.into()).spawn(move || {
            let mut state = match open() {
                Ok(state) => state,
                Err(e) => return drop(opened.send(Err(e))),
            };
            let _ = opened.send(Ok(()));
            while let Some(job) = inbox.wait() {
                // panic しても、その仕事だけが失敗する。トランザクションは Db::tx が戻している
                let _ = catch_unwind(AssertUnwindSafe(|| job(&mut state)));
            }
        })?;
        let opened = wait.recv().map_err(std::io::Error::other)?;
        Ok((opened.map(|()| Worker(shared)), thread))
    }

    async fn ask<T>(
        &self,
        lane: Lane,
        job: Job<S>,
        wait: oneshot::Receiver<std::result::Result<T, Failed>>,
    ) -> std::result::Result<T, Failed> {
        let _ticket = {
            let mut queue = self.0.lock();
            Ticket(&self.0, queue.push(lane, job))
        };
        self.0.ready.notify_one();
        wait.await.unwrap_or_else(|_| Err(Failed("panic".into())))
    }
    pub async fn run<T: Send + 'static>(
        &self,
        lane: Lane,
        work: impl FnOnce(&mut S) -> Result<T> + Send + 'static,
    ) -> std::result::Result<T, Failed> {
        let (done, wait) = oneshot::channel();
        self.ask(lane, Box::new(move |s| drop(done.send(work(s).map_err(|e| Failed(e.kind()))))), wait).await
    }
    /// work が済んだら、続きの then もする。頼んだ側がいなくなっても、work を始めていれば、then の終わりまでする
    pub async fn run_then<T: Send + 'static, R: Send + 'static, F: Future<Output = std::result::Result<R, Failed>> + Send>(
        &self,
        lane: Lane,
        work: impl FnOnce(&mut S) -> Result<T> + Send + 'static,
        then: impl FnOnce(T) -> F + Send + 'static,
    ) -> std::result::Result<R, Failed> {
        let (done, wait) = oneshot::channel();
        let runtime = Handle::current();
        let job: Job<S> = Box::new(move |s| match work(s) {
            Ok(out) => drop(runtime.spawn(async move { drop(done.send(then(out).await)) })),
            Err(e) => drop(done.send(Err(Failed(e.kind())))),
        });
        self.ask(lane, job, wait).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::db::Real;
    use crate::files::Files;

    #[test]
    fn panic_した仕事だけが失敗し_途中の変更は戻る() {
        std::panic::set_hook(Box::new(|_| {}));
        let dir = std::env::temp_dir().join(format!("eiscloud-{}", std::process::id()));
        let files = Files::new(dir.clone(), 0, 0);
        let (worker, thread) = Worker::start("db", move || App::open(":memory:", files, Box::new(Real))).unwrap();
        let worker = worker.unwrap_or_else(|e| panic!("{}", e.kind()));
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
            let failed = worker
                .run(Lane::Own, |app: &mut App| {
                    app.db.tx(|| {
                        app.db.run("INSERT INTO people VALUES ('person-x', 'x', 0, 0, 0, NULL)", [])?;
                        if true { panic!("わざと") } else { Ok(()) }
                    })
                })
                .await;
            assert_eq!(failed.err().unwrap().0, "panic");
            let count = |app: &mut App| Ok(app.db.get("SELECT count(*) FROM people", [], |r| r.get::<_, i64>(0))?.unwrap());
            assert_eq!(worker.run(Lane::Own, count).await.ok(), Some(0));
            let id = worker.run(Lane::Own, |app| crate::accounts::add_person(&app.db, app.outside(), "y", false, None)).await;
            assert!(id.is_ok());
            assert_eq!(worker.run(Lane::Own, count).await.ok(), Some(1));
        });
        drop(worker);
        thread.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 仕事が順番を書き残す、データベースのない Worker。はじめの仕事は、go に送るまで終わらない
    fn held() -> (Worker<Vec<&'static str>>, JoinHandle<()>, mpsc::Sender<()>, tokio::runtime::Runtime) {
        let (go, gate) = mpsc::channel::<()>();
        let (worker, thread) = Worker::start("test", || Ok(Vec::new())).unwrap();
        let worker = worker.unwrap_or_else(|e| panic!("{}", e.kind()));
        let gated: Job<Vec<&'static str>> = Box::new(move |_| gate.recv().unwrap());
        worker.0.lock().push(Lane::Own, gated);
        worker.0.ready.notify_one();
        while !worker.0.lock().lanes.is_empty() {
            std::thread::yield_now();
        }
        (worker, thread, go, tokio::runtime::Builder::new_current_thread().build().unwrap())
    }
    fn who(name: &str) -> Lane {
        Lane::Person(name.into())
    }
    fn say(what: &'static str) -> impl FnOnce(&mut Vec<&'static str>) -> Result<()> + Send + 'static {
        move |s| {
            s.push(what);
            Ok(())
        }
    }

    #[test]
    fn 順番は人ごとに回し_同じ人の中では頼んだ順にする() {
        let (worker, thread, go, runtime) = held();
        runtime.block_on(async {
            let all = async {
                tokio::join!(
                    biased;
                    worker.run(who("a"), say("a1")),
                    worker.run(who("a"), say("a2")),
                    worker.run(who("a"), say("a3")),
                    worker.run(who("b"), say("b1")),
                    worker.run(Lane::New, say("new")),
                    worker.run(who("b"), say("b2")),
                    async { go.send(()).unwrap() },
                )
            };
            let _ = all.await;
            let order = worker.run(Lane::Own, |s| Ok(s.clone())).await.ok().unwrap();
            assert_eq!(order, ["a1", "b1", "new", "a2", "b2", "a3"]);
        });
        drop(worker);
        thread.join().unwrap();
    }

    #[test]
    fn 頼んだ側がいなくなったら_始めていない仕事は持ち物ごと列から消え_始めた仕事は続きまでする() {
        let (worker, thread, go, runtime) = held();
        runtime.block_on(async {
            let body = Arc::new(());
            {
                let (one, two) = (body.clone(), body.clone());
                let mut gone = Box::pin(worker.run(who("a"), move |s| {
                    let _one = one;
                    say("a1")(s)
                }));
                let mut kept = Box::pin(worker.run(who("a"), move |s| {
                    let _two = two;
                    say("a2")(s)
                }));
                assert!(poll_once(&mut gone).await.is_none() && poll_once(&mut kept).await.is_none());
                assert_eq!(Arc::strong_count(&body), 3);
                drop(gone);
                assert_eq!((Arc::strong_count(&body), worker.0.lock().lanes[0].1.len()), (2, 1));
                drop(kept);
                assert!(Arc::strong_count(&body) == 1 && worker.0.lock().lanes.is_empty());
            }
            go.send(()).unwrap();
            // 始めたあとでいなくなる
            let (started, wait) = oneshot::channel();
            let (hold, held) = mpsc::channel::<()>();
            let (after, done) = oneshot::channel();
            let work = move |s: &mut Vec<&'static str>| {
                let _ = started.send(());
                held.recv().unwrap();
                say("work")(s)
            };
            let mut run = Box::pin(worker.run_then(who("a"), work, move |()| async move {
                let _ = after.send(());
                Ok(())
            }));
            assert!(poll_once(&mut run).await.is_none());
            wait.await.unwrap();
            drop(run);
            hold.send(()).unwrap();
            done.await.unwrap();
            assert_eq!(worker.run(Lane::Own, |s| Ok(s.clone())).await.ok().unwrap(), ["work"]);
        });
        drop(worker);
        thread.join().unwrap();
    }
    /// 1回だけ進める
    async fn poll_once<F: Future + Unpin>(f: &mut F) -> Option<F::Output> {
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(match std::pin::Pin::new(&mut *f).poll(cx) {
                std::task::Poll::Ready(out) => Some(out),
                std::task::Poll::Pending => None,
            })
        })
        .await
    }
}

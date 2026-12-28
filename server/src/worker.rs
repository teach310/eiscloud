//! データベースを使う仕事を、1本のスレッドで順番にする。
//! HTTP の側は待つ間もほかの接続を受けられるので、時間のかかる仕事や大きな転送が、受け付けを止めない

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::thread::{Builder, JoinHandle};

use tokio::sync::oneshot;

use crate::app::App;
use crate::db::Result;

type Job = Box<dyn FnOnce(&mut App) + Send>;

/// 仕事が失敗した。kind は、ログに書いてよい種類だけ
pub struct Failed(pub String);

pub struct Worker {
    jobs: mpsc::Sender<Job>,
}

impl Worker {
    /// open が成功してから返る
    pub fn start(open: impl FnOnce() -> Result<App> + Send + 'static) -> std::io::Result<(Result<Worker>, JoinHandle<()>)> {
        let (jobs, inbox) = mpsc::channel::<Job>();
        let (opened, wait) = mpsc::channel();
        let thread = Builder::new().name("db".into()).spawn(move || {
            let mut app = match open() {
                Ok(app) => app,
                Err(e) => return drop(opened.send(Err(e))),
            };
            let _ = opened.send(Ok(()));
            for job in inbox {
                // panic しても、その仕事だけが失敗する。トランザクションは Db::tx が戻している
                let _ = catch_unwind(AssertUnwindSafe(|| job(&mut app)));
            }
        })?;
        let opened = wait.recv().map_err(std::io::Error::other)?;
        Ok((opened.map(|()| Worker { jobs }), thread))
    }

    pub async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut App) -> Result<T> + Send + 'static,
    ) -> std::result::Result<T, Failed> {
        let (done, wait) = oneshot::channel();
        let job: Job = Box::new(move |app| drop(done.send(work(app))));
        let panicked = || Failed("panic".into());
        self.jobs.send(job).map_err(|_| panicked())?;
        wait.await.map_err(|_| panicked())?.map_err(|e| Failed(e.kind()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Real;
    use crate::files::Files;

    #[test]
    fn panic_した仕事だけが失敗し_途中の変更は戻る() {
        std::panic::set_hook(Box::new(|_| {}));
        let dir = std::env::temp_dir().join(format!("eiscloud-{}", std::process::id()));
        let files = Files::new(dir.clone(), 0, 0);
        let (worker, thread) = Worker::start(move || App::open(":memory:", files, Box::new(Real))).unwrap();
        let worker = worker.unwrap_or_else(|e| panic!("{}", e.kind()));
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
            let failed = worker
                .run(|app| {
                    app.db.tx(|| {
                        app.db.run("INSERT INTO people VALUES ('person-x', 'x', 0, 0, 0, NULL)", [])?;
                        if true { panic!("わざと") } else { Ok(()) }
                    })
                })
                .await;
            assert_eq!(failed.err().unwrap().0, "panic");
            let count = |app: &mut App| Ok(app.db.get("SELECT count(*) FROM people", [], |r| r.get::<_, i64>(0))?.unwrap());
            assert_eq!(worker.run(count).await.ok(), Some(0));
            let id = worker.run(|app| crate::accounts::add_person(&app.db, app.outside(), "y", false, None)).await;
            assert!(id.is_ok());
            assert_eq!(worker.run(count).await.ok(), Some(1));
        });
        drop(worker);
        thread.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}

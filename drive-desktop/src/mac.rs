//! `eisdrive run` の、Mac の部分。主スレッドはメニュー、別のスレッドで [`eisdrive_app::run`] を回す。
//!
//! 終わり方：同期のスレッドが片づけ終わったのを待ってから、プロセスを終える。
//! [`CLEANUP`] たっても終わらないか、待っている間に終了の合図がもう一度来たら、待たずに値 1 で終える
//! （途中で落ちても、開き直せば続きができる）。

use std::collections::BTreeSet;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::task::Poll;
use std::thread;
use std::time::Duration;

use eisdrive::ports::Ask as _;
use eisdrive_app::{Config, Front, Note, Options, Reason, Signals, Status, lock};
use eisdrive_mac::{Look, TrashBin, Watch, release_memory, utc_offset_ms};
use eisdrive_menu::mac::{App, Handle};
use tokio::signal::unix::{Signal, SignalKind, signal};

const NOT_SET_UP: &str = "使い始めていません。先に `eisdrive setup` を呼んでください";

/// 終了を始めてから、片づけを待つ長さ
const CLEANUP: Duration = Duration::from_secs(30);

/// 様子と質問を、メニューに渡す
struct Screen(Handle);

impl Front for Screen {
    fn status(&self, status: Status) {
        self.0.set_status(status);
    }
    /// 道の名前が入るので、どこにも書かない。画面に出す所は、まだない
    fn looked(&self, _: &[Note]) {}
}

/// 同期のスレッドが終わったか。終わっていれば、終了の値
#[derive(Clone, Default)]
struct Done(Arc<(Mutex<Option<i32>>, Condvar)>);

impl Done {
    fn set(&self, code: i32) {
        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(code);
        self.0.1.notify_all();
    }
    fn get(&self) -> Option<i32> {
        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// None は、`limit` たっても終わっていない
    fn wait(&self, limit: Duration) -> Option<i32> {
        let inner = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (inner, _) = self.0.1.wait_timeout_while(inner, limit, |code| code.is_none()).unwrap_or_else(PoisonError::into_inner);
        *inner
    }
    /// 片づけを待つ。[`CLEANUP`] で終わらなければ、ここでプロセスを終える
    fn wait_or_exit(&self) -> i32 {
        self.wait(CLEANUP).unwrap_or_else(|| {
            // 出せなくても終える
            let _ = writeln!(io::stderr(), "eisdrive: 片づけが終わらないので、そのまま終了します");
            std::process::exit(1)
        })
    }
}

/// `.eisdrive/` の中だけの変化は、自分の書き込みなので、捨てる。
/// ほかが1つでも混じるか、全部を見直す合図なら、捨てない
fn only_own(places: &BTreeSet<PathBuf>) -> bool {
    places.iter().all(|place| place.starts_with(".eisdrive"))
}

fn worth(look: &Look) -> bool {
    match look {
        Look::All => true,
        Look::Under(places) => !only_own(places),
    }
}

/// そろえるフォルダごとに見張って、合図を渡す
fn watch(config: &Config, signals: Signals) -> io::Result<()> {
    let (wake, woken) = channel();
    let mut watches = Vec::new();
    for (index, (_, folder)) in config.folders().into_iter().enumerate() {
        let wake = wake.clone();
        watches.push(Watch::start(&folder, move || {
            let _ = wake.send(index);
        })?);
    }
    thread::Builder::new().name("eisdrive signals".into()).spawn(move || {
        for index in woken {
            if watches[index].take().is_some_and(|look| worth(&look)) {
                signals.folder_changed();
            }
        }
    })?;
    Ok(())
}

/// メニューを終えて、プロセスを終える。同期の片づけは済んでいること。
/// メニューが開いている間は、`App::run` が戻らないので、少し待ってここで終える
fn leave(handle: &Handle, code: i32) -> ! {
    handle.quit();
    thread::sleep(Duration::from_secs(1));
    std::process::exit(code)
}

/// 次の SIGTERM か SIGINT を待つ
async fn next(terminate: &mut Signal, interrupt: &mut Signal) {
    std::future::poll_fn(|cx| {
        if terminate.poll_recv(cx).is_ready() || interrupt.poll_recv(cx).is_ready() { Poll::Ready(()) } else { Poll::Pending }
    })
    .await;
}

/// SIGTERM と SIGINT で、同期を止めて、片づけを待ってから終える。
/// 待っている間にもう一度来たら、待たずに値 1 で終える
fn on_termination(signals: Signals, handle: Handle, done: Done) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (mut terminate, mut interrupt) = {
        let _inside = runtime.enter();
        (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?)
    };
    thread::Builder::new().name("eisdrive termination".into()).spawn(move || {
        runtime.block_on(next(&mut terminate, &mut interrupt));
        signals.quit();
        let waited = done.clone();
        // 待ちながら次の合図を受けるので、待つのは別のスレッド。起こせなければ、ここで待つ
        let waiting = thread::Builder::new().name("eisdrive leaving".into()).spawn(move || {
            let code = waited.wait_or_exit();
            leave(&handle, code);
        });
        if waiting.is_err() {
            std::process::exit(done.wait_or_exit());
        }
        loop {
            runtime.block_on(next(&mut terminate, &mut interrupt));
            // 片づけが済んでいれば、終わる途中なので、そのまま
            if done.get().is_none() {
                std::process::exit(1);
            }
        }
    })?;
    Ok(())
}

/// 同期を別のスレッドで回す。panic したら、「そろっています」のまま残さず、質問も下げる
fn sync(config: Config, options: Options, signals: Signals, handle: Handle, done: Done) -> io::Result<()> {
    let screen = handle.clone();
    let running = thread::Builder::new().name("eisdrive sync".into()).spawn(move || {
        eisdrive_app::run(&config, &options, &signals, TrashBin, screen.clone(), &Screen(screen));
    })?;
    thread::Builder::new().name("eisdrive sync end".into()).spawn(move || {
        let ended = running.join();
        if ended.is_err() {
            handle.show(&[]);
            handle.set_status(Status::Stopped(Reason::Error));
        }
        done.set(i32::from(ended.is_err()));
    })?;
    Ok(())
}

pub fn run(data: PathBuf) -> Result<(), String> {
    if !data.is_absolute() {
        return Err("--data は / から始まる道で指定してください".into());
    }
    let unreadable = |e: io::Error| match e.kind() {
        io::ErrorKind::NotFound => NOT_SET_UP.to_owned(),
        kind => format!("データのフォルダを読み書きできません（{kind}）。権限と、ディスクの空きを確認してください"),
    };
    // 終わるまで持つ
    let _lock = lock(&data)
        .map_err(unreadable)?
        .ok_or("このデータのフォルダを、ほかの eisdrive が使っています。そちらを終えてから、呼んでください")?;
    let config =
        Config::load(&data).map_err(|e| format!("設定を読めません（{e}）。新しい版の eisdrive か確認してください"))?.ok_or(NOT_SET_UP)?;
    start(&config, &data).map_err(|e| format!("始められません（{e}）"))
}

fn start(config: &Config, data: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let app = App::new(config.folder.clone())?;
    let handle = app.handle();
    // 1回目の見直しが終わるまで、「そろっています」と言わない
    handle.set_status(Status::Checking);
    let (signals, done) = (Signals::default(), Done::default());
    let answered = signals.clone();
    handle.on_answer(move || answered.answered());
    on_termination(signals.clone(), handle.clone(), done.clone())?;
    watch(config, signals.clone())?;
    let options = Options { offset: utc_offset_ms(), release: Arc::new(release_memory), ..Options::new(data.to_path_buf()) };
    sync(config.clone(), options, signals.clone(), handle, done.clone())?;

    // 「終了」か、終了の合図で戻る。画面を出せなくなったときも戻るので、どれも同じに片づける
    let shown = app.run();
    signals.quit();
    let code = done.wait_or_exit();
    if shown.is_err() {
        return Err("メニューバーに出せません".into());
    }
    std::process::exit(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn under(places: &[&str]) -> Look {
        Look::Under(places.iter().map(PathBuf::from).collect())
    }

    #[test]
    fn 捨てるのは自分の置き場の中だけの合図() {
        assert!(!worth(&under(&[".eisdrive"])));
        assert!(!worth(&under(&[".eisdrive", ".eisdrive/new", ".eisdrive/old/x"])));
        // 本人の分が混じれば、捨てない
        for places in [&[""][..], &["", ".eisdrive"], &[".eisdrive/new", "a"], &["a/.eisdrive"], &[".eisdrive2"], &[".EISDRIVE"]] {
            assert!(worth(&under(places)), "{places:?}");
        }
        assert!(worth(&Look::All));
    }

    #[test]
    fn 片づけの終わりを待つ() {
        let done = Done::default();
        // 終わらなければ、期限で戻る
        assert_eq!(done.wait(Duration::from_millis(10)), None);
        assert_eq!(done.get(), None);
        let other = done.clone();
        let waiting = thread::spawn(move || other.wait(CLEANUP));
        done.set(1);
        assert_eq!(waiting.join().unwrap(), Some(1));
        assert_eq!(done.wait(Duration::ZERO), Some(1));
        assert_eq!(done.get(), Some(1));
    }
}

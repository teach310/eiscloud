//! `eisdrive run` と、引数なしの起動の、Mac の部分。主スレッドはメニュー、別のスレッドで [`eisdrive_app::run`] を回す。
//!
//! 終わり方：同期のスレッドが片づけ終わったのを待ってから、プロセスを終える。
//! [`CLEANUP`] たっても終わらないか、待っている間に終了の合図がもう一度来たら、待たずに値 1 で終える
//! （途中で落ちても、開き直せば続きができる）。

use std::collections::BTreeSet;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::task::Poll;
use std::thread;
use std::time::Duration;

use eisdrive::ports::Ask as _;
use eisdrive_app::{Config, Front, Listing, Note, Options, Reason, Signals, Status, Switched, is_paused, lock};
use eisdrive_mac::{Look, TrashBin, Watch, utc_offset_ms};
use eisdrive_menu::mac::{App, Handle, LoginItem};
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::default_data;
use crate::folders;
use crate::login::{Login, bundled};

const NOT_SET_UP: &str = "使い始めていません。先に `eisdrive setup` を呼んでください";

/// 動かせなかった理由
enum Failed {
    NotSetUp,
    /// ほかの Eisdrive が、このデータのフォルダを使っている
    Busy,
    Other(String),
}

impl Failed {
    fn message(self) -> String {
        match self {
            Failed::NotSetUp => NOT_SET_UP.into(),
            Failed::Busy => "このデータのフォルダを、ほかの Eisdrive が使っています。そちらを終えてから、呼んでください".into(),
            Failed::Other(message) => message,
        }
    }
}

/// 終了を始めてから、片づけを待つ長さ
const CLEANUP: Duration = Duration::from_secs(30);

impl LoginItem for Login {
    fn is_on(&self) -> bool {
        Login::is_on(self)
    }
    /// 失敗は、印が変わらないことで分かる
    fn toggle(&self) {
        let _ = self.set(!Login::is_on(self));
    }
}

/// 様子と質問をメニューに、フォルダの一覧と切り替えの結果を設定画面に渡す
struct Screen(Handle);

impl Front for Screen {
    fn status(&self, status: Status) {
        self.0.set_status(status);
    }
    /// 道の名前が入るので、どこにも書かない。画面に出す所は、まだない
    fn looked(&self, _: &[Note]) {}
    fn folders(&self, listing: &Listing) {
        self.0.folders(folders::listing(listing));
    }
    fn switched(&self, switched: &Switched) {
        let (key, on, result) = folders::switched(switched);
        self.0.switched(key, on, result);
    }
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

/// 同期を別のスレッドで回す。panic したら、「同期済み」のまま残さず、質問も下げる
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
            handle.stop_settings();
        }
        done.set(i32::from(ended.is_err()));
    })?;
    Ok(())
}

pub fn run(data: PathBuf, home: Option<&Path>) -> Result<(), String> {
    serve(data, home).map_err(Failed::message)
}

/// 引数なしの起動。Finder から開くと標準エラーは見えないので、できないときは窓で知らせる
pub fn open(home: Option<&Path>) -> Result<(), String> {
    let data = default_data(home).ok_or("HOME がないので、データのフォルダが決まりません")?;
    match serve(data, home) {
        Ok(()) => Ok(()),
        // もう動いている。メニューバーに出ているので、窓は出さない
        Err(e @ Failed::Busy) => Err(e.message()),
        Err(Failed::NotSetUp) => {
            tell(
                "まだ使い始めていません。ターミナルで、下のコマンドの < > を書き換えて実行してから、もう一度 Eisdrive を開いてください。登録番号は、実行したあとに聞かれます。",
                Some(&setup_command(std::env::current_exe().ok().as_deref())),
            );
            Err(NOT_SET_UP.into())
        }
        Err(Failed::Other(message)) => {
            tell(&message, None);
            Err(message)
        }
    }
}

/// ターミナルに貼れる形
fn setup_command(exe: Option<&Path>) -> String {
    let exe = exe.and_then(Path::to_str).map_or_else(|| "eisdrive".into(), |exe| format!("'{}'", exe.replace('\'', r"'\''")));
    format!("{exe} setup --url <サーバーの URL> --name <この端末の名前> --folder <そろえるフォルダ>")
}

/// 窓を出して、閉じられるまで待つ。`copy` は、写し取れるように入力欄に入れる。
/// 文字は、スクリプトに混ぜず、引数で渡す
fn tell(message: &str, copy: Option<&str>) {
    let dialog = match copy {
        Some(_) => {
            r#"display dialog (item 1 of argv) default answer (item 2 of argv) with title "Eisdrive" buttons {"OK"} default button 1"#
        }
        None => r#"display dialog (item 1 of argv) with title "Eisdrive" buttons {"OK"} default button 1"#,
    };
    let mut command = Command::new("/usr/bin/osascript");
    command.args(["-e", "on run argv", "-e", "activate", "-e", dialog, "-e", "end run", message]);
    command.args(copy);
    // 出せなくても、終わるだけ
    let _ = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn serve(data: PathBuf, home: Option<&Path>) -> Result<(), Failed> {
    if !data.is_absolute() {
        return Err(Failed::Other("--data は / から始まる道で指定してください".into()));
    }
    let unreadable = |e: io::Error| match e.kind() {
        io::ErrorKind::NotFound => Failed::NotSetUp,
        kind => Failed::Other(format!("データのフォルダを読み書きできません（{kind}）。権限と、ディスクの空きを確認してください")),
    };
    // 終わるまで持つ
    let _lock = lock(&data).map_err(unreadable)?.ok_or(Failed::Busy)?;
    let config = Config::load(&data)
        .map_err(|e| Failed::Other(format!("設定を読めません（{e}）。新しい版の Eisdrive か確認してください")))?
        .ok_or(Failed::NotSetUp)?;
    start(&config, &data, login(&data, home)).map_err(|e| Failed::Other(format!("始められません（{e}）")))
}

/// 「ログイン時に開く」は引数なしで開くので、決まったデータのフォルダを、`.app` の中から回しているときだけ出す
fn login(data: &Path, home: Option<&Path>) -> Option<Login> {
    let default = default_data(home)?.canonicalize().ok()?;
    if data.canonicalize().ok()? != default {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    Login::new(home?, &bundled(exe)?)
}

fn start(config: &Config, data: &Path, login: Option<Login>) -> Result<(), Box<dyn std::error::Error>> {
    let app = App::new(config.folder.clone())?;
    let handle = app.handle();
    // 1回目の見直しが終わるまで、「同期済み」と言わない
    handle.set_status(if is_paused(data) { Status::Paused } else { Status::Checking });
    let (signals, done) = (Signals::default(), Done::default());
    let answered = signals.clone();
    handle.on_answer(move || answered.answered());
    let pressed = signals.clone();
    handle.on_pause(move |pause| if pause { pressed.pause() } else { pressed.resume() });
    let shown = signals.clone();
    handle.on_settings(move |open| if open { shown.show_folders() } else { shown.hide_folders() });
    let switched = signals.clone();
    handle.on_switch(move |request| switched.switch(folders::area(request.key.group), request.key.id, request.on));
    if let Some(login) = login {
        handle.login_item(login);
    }
    on_termination(signals.clone(), handle.clone(), done.clone())?;
    watch(config, signals.clone())?;
    let options = Options { offset: utc_offset_ms(), ..Options::new(data.to_path_buf()) };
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
    fn 使い始めのコマンドは_道を引用符で囲む() {
        let command = setup_command(Some(Path::new("/a b/it's.app/Contents/MacOS/eisdrive")));
        assert!(command.starts_with(r"'/a b/it'\''s.app/Contents/MacOS/eisdrive' setup --url "), "{command}");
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

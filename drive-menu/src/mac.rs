//! Mac のメニューバーと設定画面。画面を変えるのは、主スレッドだけ。ほかのスレッドは [`Handle`] で様子、質問、一覧を渡す。

use crate::settings::{Area, Key, Panel, Refused, Request};
use crate::window::{Press, Window};
use crate::{Action, Board, Picture, Row, Status, View, icon, same_items};
use eisdrive::gate::{Answer, Question};
use eisdrive::ports::Ask;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as Typed, ModifiersState, NamedKey};
use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use winit::window::WindowId;

type Failure = Box<dyn Error>;

/// 「ログイン時に開く」の実体。どこに何を置くかは、呼ぶ側が決める。どちらも主スレッドから呼ぶので、すぐ返ること
pub trait LoginItem: Send + Sync {
    /// いま入っているか。印は、覚えずに毎回これで決める
    fn is_on(&self) -> bool;
    /// 入っていれば外し、なければ入れる。失敗したら、何も変えない
    fn toggle(&self);
}

struct Shared {
    board: Mutex<Board>,
    proxy: EventLoopProxy<()>,
    /// 起こす合図が、まだ届いていない。何度替えても、合図は1つしか並べない
    queued: AtomicBool,
    quit: AtomicBool,
    open: AtomicBool,
    /// アイコンが押された。いまのメニューが開く
    clicked: AtomicBool,
    /// 本人が答えたときに呼ぶ
    answered: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// 本人が「一時停止」（true）か「再開」（false）を押したときに呼ぶ
    paused: OnceLock<Box<dyn Fn(bool) + Send + Sync>>,
    /// なければ、項目を出さない
    login: OnceLock<Box<dyn LoginItem>>,
    /// 設定画面の中身
    panel: Mutex<Panel>,
    /// 「設定…」が押された
    settings: AtomicBool,
    /// 設定画面を開いた（true）、閉じたときに呼ぶ
    shown: OnceLock<Box<dyn Fn(bool) + Send + Sync>>,
    /// 本人がフォルダを切り替えたときに呼ぶ
    switched: OnceLock<Box<dyn Fn(Request) + Send + Sync>>,
}

impl Shared {
    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn panel(&self) -> MutexGuard<'_, Panel> {
        self.panel.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn wake(&self) {
        if !self.queued.swap(true, SeqCst) {
            // 画面がもう終わっていれば、合図はいらない
            let _ = self.proxy.send_event(());
        }
    }
}

/// どのスレッドからでも使える口
#[derive(Clone)]
pub struct Handle(Arc<Shared>);

impl Handle {
    pub fn set_status(&self, status: Status) {
        self.0.board().set_status(status);
        self.0.wake();
    }
    /// メニューを終える。[`App::run`] が戻る。
    /// メニューが開いている間は、閉じるまで `App::run` は戻らない。呼んだ側は、`run` が戻るのを期限なしで待たない
    pub fn quit(&self) {
        self.0.quit.store(true, SeqCst);
        self.0.wake();
    }
    /// 本人が答えるたびに呼ぶものを決める。1回だけ効く。主スレッドから呼ぶので、すぐ返ること。
    /// 答えは [`Ask::answers`] で受け取る
    pub fn on_answer(&self, call: impl Fn() + Send + Sync + 'static) {
        let _ = self.0.answered.set(Box::new(call));
    }
    /// 本人が「一時停止」（true）か「再開」（false）を押すたびに呼ぶものを決める。1回だけ効く。
    /// 主スレッドから呼ぶので、すぐ返ること。メニューは、[`Handle::set_status`] で様子が替わるまで変わらない
    pub fn on_pause(&self, call: impl Fn(bool) + Send + Sync + 'static) {
        let _ = self.0.paused.set(Box::new(call));
    }
    /// 「ログイン時に開く」の項目を出す。1回だけ効く
    pub fn login_item(&self, item: impl LoginItem + 'static) {
        let _ = self.0.login.set(Box::new(item));
        self.0.wake();
    }
    /// 設定画面を開いた（true）、閉じた（false）ときに呼ぶものを決める。1回だけ効く。
    /// 主スレッドから呼ぶので、すぐ返ること。一覧は [`Handle::folders`] で渡す
    pub fn on_settings(&self, call: impl Fn(bool) + Send + Sync + 'static) {
        let _ = self.0.shown.set(Box::new(call));
    }
    /// 本人がフォルダを切り替えるたびに呼ぶものを決める。1回だけ効く。主スレッドから呼ぶので、すぐ返ること。
    /// 結果は [`Handle::switched`] で返す
    pub fn on_switch(&self, call: impl Fn(Request) + Send + Sync + 'static) {
        let _ = self.0.switched.set(Box::new(call));
    }
    /// フォルダの一覧を渡す。設定画面を閉じていれば、捨てる
    pub fn folders(&self, listing: Vec<Area>) {
        self.0.panel().folders(listing);
        self.0.wake();
    }
    /// 切り替えの結果を渡す
    pub fn switched(&self, key: Key, on: bool, result: Result<(), Refused>) {
        self.0.panel().switched(key, on, result);
        self.0.wake();
    }
    /// 同期が終わって、一覧も結果も届かなくなった
    pub fn stop_settings(&self) {
        self.0.panel().stop();
        self.0.wake();
    }
    /// 「設定…」を押したのと同じ
    pub fn open_settings(&self) {
        self.0.settings.store(true, SeqCst);
        self.0.wake();
    }
    /// 試験用。メニューを開く。閉じるまで、画面は替わらない
    pub fn open_menu(&self) {
        self.0.open.store(true, SeqCst);
        self.0.wake();
    }
}

impl Ask for Handle {
    fn show(&self, questions: &[&Question]) {
        self.0.board().show(questions);
        self.0.wake();
    }
    fn answers(&self) -> Vec<(u64, Answer)> {
        self.0.board().answers()
    }
}

pub struct App {
    events: EventLoop<()>,
    shared: Arc<Shared>,
    folder: PathBuf,
}

impl App {
    /// 主スレッドで呼ぶ。`folder` は、そろえるフォルダ。Dock には出さず、前に出ているアプリも変えない
    pub fn new(folder: PathBuf) -> Result<App, Failure> {
        let events = EventLoop::<()>::with_user_event()
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_activate_ignoring_other_apps(false)
            // 設定画面を開いている間に、⌘Q で片づけずに終わらないようにする
            .with_default_menu(false)
            .build()?;
        let shared = Arc::new(Shared {
            board: Mutex::default(),
            proxy: events.create_proxy(),
            queued: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            open: AtomicBool::new(false),
            clicked: AtomicBool::new(false),
            answered: OnceLock::new(),
            paused: OnceLock::new(),
            login: OnceLock::new(),
            panel: Mutex::default(),
            settings: AtomicBool::new(false),
            shown: OnceLock::new(),
            switched: OnceLock::new(),
        });
        Ok(App { events, shared, folder })
    }

    pub fn handle(&self) -> Handle {
        Handle(self.shared.clone())
    }

    /// 終了が押されるか、[`Handle::quit`] まで戻らない。
    /// 1つのプロセスで1回だけ呼び、戻ったらプロセスを終える（メニューのイベントの受け口は、外せない）
    pub fn run(self) -> Result<(), Failure> {
        let shared = self.shared.clone();
        let folder = self.folder.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| match Action::parse(event.id().as_ref()) {
            Some(Action::Answer(no, answer)) => {
                shared.board().press(no, answer);
                shared.wake();
                if let Some(answered) = shared.answered.get() {
                    answered();
                }
            }
            Some(Action::OpenFolder) => open(&folder),
            Some(Action::Settings) => Handle(shared.clone()).open_settings(),
            Some(Action::ToggleLogin) => {
                if let Some(login) = shared.login.get() {
                    login.toggle();
                }
                // 押した項目の印は勝手に替わるので、実際の様子に合わせ直す
                shared.wake();
            }
            Some(action @ (Action::Pause | Action::Resume)) => {
                if let Some(paused) = shared.paused.get() {
                    paused(action == Action::Pause);
                }
            }
            Some(Action::Quit) => Handle(shared.clone()).quit(),
            None => {}
        })));
        let shared = self.shared.clone();
        // メニューが開く直前に呼ばれる
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click { button_state: MouseButtonState::Down, .. } = event {
                shared.clicked.store(true, SeqCst);
                // 印は外で替わることがあるので、開くたびに読み直す
                shared.wake();
            }
        }));
        let mut resident =
            Resident { shared: self.shared, folder: self.folder, screen: None, window: None, modifiers: Default::default(), failed: None };
        self.events.run_app(&mut resident)?;
        resident.failed.map_or(Ok(()), Err)
    }
}

/// 絶対の道の、ふつうのフォルダ（リンクではない）。`.app` は、開くと動いてしまうので除く
fn openable(folder: &Path) -> bool {
    folder.is_absolute()
        && !folder.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
        && folder.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn open(folder: &Path) {
    if !openable(folder) {
        return;
    }
    let child = Command::new("/usr/bin/open").arg(folder).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    if let Ok(mut child) = child {
        // 終わったものを残さない
        std::thread::spawn(move || child.wait());
    }
}

struct Screen {
    tray: TrayIcon,
    view: View,
    menu: Menu,
    /// いちばん上の、様子の行
    first: MenuItem,
    /// 「ログイン時に開く」
    check: Option<CheckMenuItem>,
    /// 最後にアイコンを押したときのメニュー。開いているかもしれないので捨てない（捨てると、閉じてしまう）
    shown: Option<Menu>,
}

struct Resident {
    shared: Arc<Shared>,
    folder: PathBuf,
    screen: Option<Screen>,
    /// 開いている設定画面
    window: Option<Window>,
    modifiers: ModifiersState,
    failed: Option<Failure>,
}

/// `&` は、次の文字の下線の印として消される
fn plain(text: &str) -> String {
    text.replace('&', "&&")
}

fn append(menu: &dyn Fn(&dyn tray_icon::menu::IsMenuItem) -> tray_icon::menu::Result<()>, row: &Row) -> Result<Option<MenuItem>, Failure> {
    match row {
        Row::Separator => menu(&PredefinedMenuItem::separator())?,
        // 中の行には置かない。いちばん上の階層は、[`build`] が作る
        Row::Check { text, checked, action } => menu(&CheckMenuItem::with_id(action.id(), plain(text), true, *checked, None))?,
        Row::Line { text, enabled, children, .. } if !children.is_empty() => {
            let inner = Submenu::new(plain(text), *enabled);
            for child in children {
                append(&|item| inner.append(item), child)?;
            }
            menu(&inner)?;
        }
        Row::Line { text, enabled, action, .. } => {
            let item = match action {
                Some(action) => MenuItem::with_id(action.id(), plain(text), *enabled, None),
                None => MenuItem::new(plain(text), *enabled, None),
            };
            menu(&item)?;
            return Ok(Some(item));
        }
    }
    Ok(None)
}

struct Built {
    menu: Menu,
    first: MenuItem,
    check: Option<CheckMenuItem>,
}

fn build(rows: &[Row]) -> Result<Built, Failure> {
    let menu = Menu::new();
    let (mut first, mut check) = (None, None);
    for row in rows {
        // 印を直せるように、手元に残す
        if let Row::Check { text, checked, action } = row {
            let item = CheckMenuItem::with_id(action.id(), plain(text), true, *checked, None);
            menu.append(&item)?;
            check = Some(item);
            continue;
        }
        let item = append(&|item| menu.append(item), row)?;
        first = first.or(item);
    }
    Ok(Built { menu, first: first.ok_or("メニューに行がない")?, check })
}

fn image(picture: Picture) -> Result<Icon, Failure> {
    Ok(Icon::from_rgba(icon::draw(picture), icon::SIZE, icon::SIZE)?)
}

impl Screen {
    fn new(view: View) -> Result<Screen, Failure> {
        let Built { menu, first, check } = build(&view.rows)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_icon_templated(image(view.picture)?)
            .with_tooltip(&view.tooltip)
            .build()?;
        Ok(Screen { tray, view, menu, first, check, shown: None })
    }

    /// 変わった所だけを直す
    fn update(&mut self, view: View) -> Result<(), Failure> {
        if view == self.view {
            return Ok(());
        }
        if view.picture != self.view.picture {
            self.tray.set_icon_templated(Some(image(view.picture)?))?;
        }
        if view.tooltip != self.view.tooltip {
            self.tray.set_tooltip(Some(&view.tooltip))?;
        }
        if view.rows != self.view.rows {
            // 残りの数やチェックの印だけが替わったときは、作り直さない。開いているメニューの中でも替わる
            if same_items(&self.view.rows, &view.rows) {
                if let Some(Row::Line { text, .. }) = view.rows.first() {
                    self.first.set_text(plain(text));
                }
                // 印は、呼んだ側が合わせる
            } else {
                let Built { menu, first, check } = build(&view.rows)?;
                self.tray.set_menu(Some(Box::new(menu.clone())));
                (self.menu, self.first, self.check) = (menu, first, check);
            }
        }
        self.view = view;
        Ok(())
    }
}

impl Resident {
    fn refresh(&mut self) -> Result<(), Failure> {
        // いまのメニューを替えるのは、ここだけ。押されたあとに替える前なら、いまのものが開いている
        if self.shared.clicked.swap(false, SeqCst)
            && let Some(screen) = &mut self.screen
        {
            screen.shown = Some(screen.menu.clone());
        }
        let folder = openable(&self.folder);
        let mut view = self.shared.board().view(folder);
        let login = self.shared.login.get().map(|l| l.is_on());
        if let Some(on) = login {
            view = view.with_login(on);
        }
        match &mut self.screen {
            Some(screen) => {
                screen.update(view)?;
                // 見た目の中身が同じでも、押した項目の印は替わっている
                if let (Some(item), Some(on)) = (&screen.check, login) {
                    item.set_checked(on);
                }
            }
            None => self.screen = Some(Screen::new(view)?),
        }
        Ok(())
    }

    /// 「設定…」が押されていれば、開くか、前に出す
    fn open_window(&mut self, events: &ActiveEventLoop) {
        if !self.shared.settings.swap(false, SeqCst) {
            return;
        }
        if let Some(window) = &self.window {
            window.front();
            return;
        }
        self.shared.panel().show();
        // 作れなくても、メニューと同期は続ける
        self.window = Window::open(events);
        if self.window.is_none() {
            self.shared.panel().hide();
        } else if let Some(shown) = self.shared.shown.get() {
            shown(true);
        }
    }

    fn close_window(&mut self) {
        if self.window.take().is_none() {
            return;
        }
        self.shared.panel().hide();
        if let Some(shown) = self.shared.shown.get() {
            shown(false);
        }
    }

    /// 押されたものを取り込んでから、画面を写し直す。順を逆にすると、押した向きを上書きする
    fn sync_window(&mut self) {
        let Some(window) = &mut self.window else { return };
        let mut requests = Vec::new();
        let lines = {
            let mut panel = self.shared.panel();
            for press in window.presses() {
                match press {
                    Press::Switch(key, on) => requests.extend(panel.press(&key, on)),
                    Press::Expand(key, open) => panel.expand(&key, open),
                }
            }
            panel.lines()
        };
        window.render(lines);
        if let Some(switched) = self.shared.switched.get() {
            requests.into_iter().for_each(switched);
        }
    }
}

impl ApplicationHandler<()> for Resident {
    fn new_events(&mut self, events: &ActiveEventLoop, cause: StartCause) {
        if cause == StartCause::Init {
            events.set_control_flow(ControlFlow::Wait);
            self.user_event(events, ());
        }
    }

    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn window_event(&mut self, _: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.window.as_ref().is_none_or(|w| w.id() != id) {
            return;
        }
        match event {
            WindowEvent::CloseRequested => self.close_window(),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } if event.state.is_pressed() => {
                let close = match &event.logical_key {
                    Typed::Named(NamedKey::Escape) => true,
                    Typed::Character(c) => self.modifiers.super_key() && c.eq_ignore_ascii_case("w"),
                    _ => false,
                };
                if close {
                    self.close_window();
                }
            }
            WindowEvent::Resized(_) => self.sync_window(),
            _ => {}
        }
    }

    /// 部品を押したこと、送ったことは、知らせが来ないので、イベントのあとに見る。時間では見に行かない
    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        let Some(window) = &mut self.window else { return };
        // 押されたものを先に取り込む。送って遠くなった行は、部品ごと捨てるため
        if !window.presses().is_empty() || window.resized() {
            self.sync_window();
        } else {
            window.follow();
        }
    }

    fn user_event(&mut self, events: &ActiveEventLoop, (): ()) {
        // 先に下ろす。ここから後に替わった分は、もう一度起こされる
        self.shared.queued.store(false, SeqCst);
        if self.shared.quit.load(SeqCst) {
            events.exit();
            return;
        }
        if let Err(e) = self.refresh() {
            self.failed = Some(e);
            events.exit();
            return;
        }
        self.open_window(events);
        self.sync_window();
        if self.shared.open.swap(false, SeqCst)
            && let Some(screen) = &mut self.screen
        {
            screen.shown = Some(screen.menu.clone());
            // 閉じるまで戻らない
            screen.tray.show_menu();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 開くのは絶対の道のふつうのフォルダだけ() {
        let dir = std::env::temp_dir().join(format!("eisdrive-menu-test-{}", std::process::id()));
        let (folder, file, link, app) = (dir.join("folder"), dir.join("file"), dir.join("link"), dir.join("x.App"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(&file, b"").unwrap();
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        assert!(openable(&folder));
        for bad in [&file, &link, &app, &dir.join("none"), Path::new("."), Path::new("")] {
            assert!(!openable(bad));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn 名前の中の印は消されないようにする() {
        assert_eq!(plain("A&B && C"), "A&&B &&&& C");
    }
}

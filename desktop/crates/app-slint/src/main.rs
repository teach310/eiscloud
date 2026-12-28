//! 画面の部品に Slint を使う案。

use std::cell::RefCell;

use slint::winit_030::{WinitWindowAccessor, winit};
use slint::{CloseRequestResponse, ComponentHandle, SharedString};
use trial_core::control::{self, Action, Options, SettingsProcess};
use trial_core::tray::Tray;
use trial_core::{cli, place, settings};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
#[cfg(target_os = "macos")]
use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use winit::window::WindowId;

type Failure = Box<dyn std::error::Error>;

slint::slint! {
    #[edition = "1.19"]
    import { VerticalBox, HorizontalBox, Button, LineEdit, CheckBox } from "std-widgets.slint";

    export component SettingsWindow inherits Window {
        title: "eisdrive 試作の設定（Slint）";
        preferred-width: 420px;
        preferred-height: 260px;
        in-out property <string> name <=> name-box.text;
        in-out property <string> memo <=> memo-box.text;
        in property <string> told: "";
        callback save();
        VerticalBox {
            Text { text: "この Mac の呼び名"; }
            name-box := LineEdit { placeholder-text: "例：書斎のパソコン"; }
            Text { text: "メモ"; }
            memo-box := LineEdit { }
            Text { text: "届いた文字：" + root.name + "／" + root.memo; wrap: word-wrap; }
            HorizontalBox {
                Text { text: root.told; vertical-alignment: center; }
                Button { text: "保存"; clicked => { root.save(); } }
            }
        }
    }
}

fn main() -> Result<(), Failure> {
    if cli::run() {
        return Ok(());
    }
    let options = Options::parse(std::env::args().skip(1));
    place::ready()?;
    if options.settings_only {
        choose(&options)?;
        let window = settings_window()?;
        window.show()?;
        front(&window, &options);
        slint::run_event_loop()?;
        return Ok(());
    }
    if options.same_process { same_process(options) } else { separate(options) }
}

/// Slint の土台を選ぶ。Dock に出さない設定も、ここで渡す
fn choose(options: &Options) -> Result<(), Failure> {
    #[allow(unused_mut)]
    let mut events = EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    events.with_activation_policy(ActivationPolicy::Accessory).with_activate_ignoring_other_apps(!options.quiet);
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_event_loop_builder(events)
        .select()?;
    Ok(())
}

fn settings_window() -> Result<SettingsWindow, Failure> {
    let window = SettingsWindow::new()?;
    let (name, memo) = settings::load();
    window.set_name(name.into());
    window.set_memo(memo.into());
    let weak = window.as_weak();
    window.on_save(move || {
        if let Some(window) = weak.upgrade() {
            let told = match settings::save(&window.get_name(), &window.get_memo()) {
                Ok(()) => "保存しました",
                Err(_) => "保存できませんでした",
            };
            window.set_told(SharedString::from(told));
        }
    });
    Ok(window)
}

/// メニューから開いたときは、窓を前に出してすぐ打てるようにする
fn front(window: &SettingsWindow, options: &Options) {
    if !options.quiet {
        window.window().with_winit_window(|w| w.focus_window());
    }
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
    static WINDOW: RefCell<Option<SettingsWindow>> = const { RefCell::new(None) };
}

/// 案A：常駐と設定の窓が同じプロセス
fn same_process(options: Options) -> Result<(), Failure> {
    choose(&options)?;
    let resident = trial_core::watch_resident();
    let control = options.control;
    let act = move |action: Action| {
        let options = options.clone();
        let _ = slint::invoke_from_event_loop(move || match action {
            Action::Show(status) => TRAY.with_borrow(|t| {
                if let Some(tray) = t {
                    tray.show(status);
                }
            }),
            Action::Open => {
                if WINDOW.with_borrow(Option::is_none)
                    && let Ok(window) = settings_window()
                {
                    // 閉じたら部品ごと捨てる
                    window.window().on_close_requested(|| {
                        let _ = slint::invoke_from_event_loop(|| WINDOW.set(None));
                        CloseRequestResponse::HideWindow
                    });
                    let _ = window.show();
                    WINDOW.set(Some(window));
                }
                WINDOW.with_borrow(|w| {
                    if let Some(window) = w {
                        front(window, &options);
                    }
                });
            }
            Action::Close => {
                if let Some(window) = WINDOW.take() {
                    let _ = window.hide();
                }
            }
            Action::Quit => {
                let _ = slint::quit_event_loop();
            }
        });
    };
    if control {
        control::listen(act.clone());
    }
    slint::invoke_from_event_loop(move || match Tray::new(act) {
        Ok(tray) => TRAY.set(Some(tray)),
        Err(e) => eprintln!("アイコンを出せない: {e}"),
    })?;
    slint::run_event_loop_until_quit()?;
    TRAY.set(None);
    drop(resident);
    Ok(())
}

/// 案B：常駐はアイコンだけ。設定の窓は別のプロセスで、閉じたら終わる
fn separate(options: Options) -> Result<(), Failure> {
    #[allow(unused_mut)]
    let mut builder = EventLoop::<Action>::with_user_event();
    #[cfg(target_os = "macos")]
    builder.with_activation_policy(ActivationPolicy::Accessory).with_activate_ignoring_other_apps(false);
    let events = builder.build()?;
    let proxy = events.create_proxy();
    let send = move |action| {
        let _ = proxy.send_event(action);
    };
    if options.control {
        control::listen(send.clone());
    }
    let mut resident = Resident { send: Some(Box::new(send)), tray: None, settings: SettingsProcess::default(), quiet: options.quiet };
    let _watch = trial_core::watch_resident();
    events.run_app(&mut resident)?;
    Ok(())
}

struct Resident {
    send: Option<Box<dyn Fn(Action) + Send + Sync>>,
    tray: Option<Tray>,
    settings: SettingsProcess,
    quiet: bool,
}

impl ApplicationHandler<Action> for Resident {
    fn new_events(&mut self, events: &ActiveEventLoop, cause: StartCause) {
        if cause == StartCause::Init {
            events.set_control_flow(ControlFlow::Wait);
            if let Some(send) = self.send.take() {
                match Tray::new(send) {
                    Ok(tray) => self.tray = Some(tray),
                    Err(e) => eprintln!("アイコンを出せない: {e}"),
                }
            }
        }
    }

    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    fn user_event(&mut self, events: &ActiveEventLoop, action: Action) {
        match action {
            Action::Show(status) => {
                if let Some(tray) = &self.tray {
                    tray.show(status);
                }
            }
            Action::Open => self.settings.open(self.quiet),
            Action::Close => self.settings.close(),
            Action::Quit => {
                self.settings.close();
                events.exit();
            }
        }
    }
}

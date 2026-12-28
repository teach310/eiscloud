//! 画面の部品に、OS の WebView（tao + wry。Tauri の土台と同じもの）を使う案。

use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopWindowTarget};
#[cfg(target_os = "macos")]
use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
use tao::window::{Window, WindowBuilder};
use trial_core::control::{self, Action, Options, SettingsProcess};
use trial_core::tray::Tray;
use trial_core::{cli, place, settings};
use wry::{WebView, WebViewBuilder};

type Failure = Box<dyn std::error::Error>;

const PAGE: &str = include_str!("settings.html");

fn main() -> Result<(), Failure> {
    if cli::run() {
        return Ok(());
    }
    let options = Options::parse(std::env::args().skip(1));
    place::ready()?;
    #[allow(unused_mut)]
    let mut events = EventLoopBuilder::<Action>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        events.set_activation_policy(ActivationPolicy::Accessory);
        events.set_activate_ignoring_other_apps(options.settings_only && !options.quiet);
    }
    run(events, options)
}

/// 先に WebView、あとで窓を捨てる
struct Page {
    _view: WebView,
    window: Window,
}

fn open(target: &EventLoopWindowTarget<Action>, options: &Options) -> Result<Page, Failure> {
    let window = WindowBuilder::new()
        .with_title("eisdrive 試作の設定（WebView）")
        .with_inner_size(LogicalSize::new(420.0, 260.0))
        .with_focused(!options.quiet)
        .build(target)?;
    let (name, memo) = settings::load();
    let page = PAGE.replace("{{name}}", &escape(&name)).replace("{{memo}}", &escape(&memo));
    let view = WebViewBuilder::new()
        .with_html(page)
        // 設定の窓から外のページへは移らせない
        .with_navigation_handler(|url| url.starts_with("about:") || url.starts_with("data:"))
        .with_ipc_handler(|request| {
            let mut lines = request.body().splitn(2, '\n');
            let (name, memo) = (lines.next().unwrap_or(""), lines.next().unwrap_or(""));
            if settings::save(name, memo).is_err() {
                eprintln!("保存できない");
            }
        })
        .build(&window)?;
    if !options.quiet {
        window.set_focus();
    }
    Ok(Page { _view: view, window })
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

fn run(events: EventLoop<Action>, options: Options) -> Result<(), Failure> {
    let proxy = events.create_proxy();
    let send = move |action| {
        let _ = proxy.send_event(action);
    };
    if options.control {
        control::listen(send.clone());
    }
    let mut watch = (!options.settings_only).then(trial_core::watch_resident);
    let mut tray: Option<Tray> = None;
    let mut page: Option<Page> = None;
    let mut child = SettingsProcess::default();
    events.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                if options.settings_only {
                    page = open(target, &options).inspect_err(|e| eprintln!("窓を出せない: {e}")).ok();
                } else {
                    tray = Tray::new(send.clone()).inspect_err(|e| eprintln!("アイコンを出せない: {e}")).ok();
                }
            }
            Event::UserEvent(Action::Show(status)) => {
                if let Some(tray) = &tray {
                    tray.show(status);
                }
            }
            Event::UserEvent(Action::Open) if options.same_process => match &page {
                Some(page) if !options.quiet => page.window.set_focus(),
                Some(_) => {}
                None => page = open(target, &options).inspect_err(|e| eprintln!("窓を出せない: {e}")).ok(),
            },
            Event::UserEvent(Action::Open) => child.open(options.quiet),
            Event::UserEvent(Action::Close) => {
                page = None;
                child.close();
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                page = None;
                if options.settings_only {
                    *flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(Action::Quit) => {
                child.close();
                tray = None;
                watch = None;
                *flow = ControlFlow::Exit;
            }
            _ => {}
        }
        let _ = &watch;
    })
}

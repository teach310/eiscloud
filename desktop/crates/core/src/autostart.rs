//! ログインしたときの自動起動。2つの方法を比べる。
//! - `agent`: `~/Library/LaunchAgents` に設定ファイルを置く
//! - `login`: macOS 13 からの「ログイン時に開く」への登録（SMAppService）

#[cfg(target_os = "macos")]
mod mac {
    use auto_launch::{AutoLaunch, MacOSLaunchMode};
    use smappservice_rs::{AppService, ServiceType};

    pub const LABEL: &str = "dev.eisdrive.trial.agent";

    pub fn run(way: &str, what: &str) -> String {
        let Ok(exe) = std::env::current_exe() else { return "自分の場所が分からない".into() };
        let mode = match way {
            "agent" => MacOSLaunchMode::LaunchAgent,
            "login" => MacOSLaunchMode::SMAppService,
            _ => return "agent | login".into(),
        };
        let none: [&str; 0] = [];
        let auto = AutoLaunch::new(LABEL, &exe.to_string_lossy(), mode, &none, &["dev.eisdrive.trial.web", "dev.eisdrive.trial.slint"], "");
        let done = match what {
            "on" => auto.enable(),
            "off" => auto.disable(),
            "status" => Ok(()),
            "open-settings" => {
                AppService::open_system_settings_login_items();
                Ok(())
            }
            _ => return "on | off | status | open-settings".into(),
        };
        let now = match way {
            "login" => format!("{:?}", AppService::new(ServiceType::MainApp).status()),
            _ => format!("設定ファイルあり={:?}", auto.is_enabled().ok()),
        };
        match done {
            Ok(()) => format!("できた。いま: {now}"),
            Err(e) => format!("失敗 {e}。いま: {now}"),
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::run;

#[cfg(not(target_os = "macos"))]
pub fn run(_: &str, _: &str) -> String {
    "この試作は macOS だけ".into()
}

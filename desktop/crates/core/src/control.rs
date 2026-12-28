//! アプリへの指図。メニューからと、試験のための標準入力（`--control`）からの両方で同じものを使う。

use std::io::BufRead;

use crate::icon::Status;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Show(Status),
    Open,
    Close,
    Quit,
}

impl Action {
    pub fn parse(text: &str) -> Option<Action> {
        match text.trim() {
            "open" => Some(Action::Open),
            "close" => Some(Action::Close),
            "quit" => Some(Action::Quit),
            other => Status::from_key(other).map(Action::Show),
        }
    }
}

/// 標準入力を1行ずつ読む。閉じられたら終わる
pub fn listen(send: impl Fn(Action) + Send + 'static) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if let Some(action) = Action::parse(&line) {
                send(action);
            }
        }
    });
}

/// 起動のしかた
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// 設定の窓を、常駐と同じプロセスで開く（付けなければ別のプロセス）
    pub same_process: bool,
    /// 設定の窓だけを出すプロセス
    pub settings_only: bool,
    /// 標準入力から指図を受ける
    pub control: bool,
    /// 窓を出しても、ほかのアプリの前に出て入力を奪わない
    pub quiet: bool,
}

impl Options {
    pub fn parse(args: impl Iterator<Item = String>) -> Options {
        let mut options = Options::default();
        for arg in args {
            match arg.as_str() {
                "--same-process" => options.same_process = true,
                "--settings" => options.settings_only = true,
                "--control" => options.control = true,
                "--quiet" => options.quiet = true,
                _ => {}
            }
        }
        options
    }
}

/// 設定の窓を出す別プロセス。2つは開かない
#[derive(Default)]
pub struct SettingsProcess(Option<std::process::Child>);

impl SettingsProcess {
    pub fn open(&mut self, quiet: bool) {
        if let Some(child) = &mut self.0
            && matches!(child.try_wait(), Ok(None))
        {
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        let mut command = std::process::Command::new(exe);
        command.arg("--settings");
        if quiet {
            command.arg("--quiet");
        }
        self.0 = command.stdin(std::process::Stdio::null()).spawn().ok();
    }

    pub fn close(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 指図を読める() {
        assert_eq!(Action::parse("open\n"), Some(Action::Open));
        assert_eq!(Action::parse("failed"), Some(Action::Show(Status::Failed)));
        assert_eq!(Action::parse("???"), None);
    }

    #[test]
    fn 起動のしかたを読める() {
        let o = Options::parse(["--quiet", "--settings"].into_iter().map(String::from));
        assert!(o.quiet && o.settings_only && !o.same_process && !o.control);
    }
}

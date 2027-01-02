//! eisdrive のアプリ。`setup` で使い始め、`run` でメニューバーに出して、そろえ続ける。
//! 部品は `drive-app/` がつなぎ、ここは OS のものを渡す。決まりは docs/eisdrive.md の「アプリ」。
//!
//! 引数なしで開いたとき（`.app` を開いたとき）は、決まったデータのフォルダで `run` と同じに動く。
//!
//! 標準エラーに出すのは、次に何をすればよいかだけ。中身、名前、ID、登録番号、鍵は出さない。

#![forbid(unsafe_code)]

// 型を写すだけの所と、plist を扱う所は OS に依らないので、試験は CI（Linux）でも回す
#[cfg(any(target_os = "macos", test))]
mod folders;
#[cfg(any(target_os = "macos", test))]
mod login;
#[cfg(target_os = "macos")]
mod mac;
mod setup;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "使い方：
  eisdrive setup --url <サーバーの URL> --name <この端末の名前> --folder <そろえるフォルダ> [--data <データのフォルダ>] [--family]
      登録番号は、引数ではなく、標準入力に1行で入れる。--family は、「家族」がなければ作る
      --data を省くと、~/Library/Application Support/eisdrive
  eisdrive run --data <データのフォルダ>
  eisdrive
      ~/Library/Application Support/eisdrive で、run と同じに動く";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Setup(setup::Arguments),
    Run {
        data: PathBuf,
    },
    /// 引数なし
    Open,
}

/// 決まったデータのフォルダ。HOME が絶対の道でなければ None
fn default_data(home: Option<&Path>) -> Option<PathBuf> {
    home.map(|home| home.join("Library/Application Support/eisdrive"))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute())
}

fn parse(mut args: impl Iterator<Item = OsString>, default: Option<&Path>) -> Option<Command> {
    let Some(command) = args.next() else {
        return Some(Command::Open);
    };
    let command = command.into_string().ok()?;
    let (mut url, mut name, mut folder, mut data, mut family) = (None, None, None, None, false);
    while let Some(arg) = args.next() {
        let slot = match (command.as_str(), arg.to_str()?) {
            ("setup", "--url") => &mut url,
            ("setup", "--name") => &mut name,
            ("setup", "--folder") => &mut folder,
            ("setup" | "run", "--data") => &mut data,
            ("setup", "--family") if !family => {
                family = true;
                continue;
            }
            _ => return None,
        };
        if slot.replace(args.next()?).is_some() {
            return None;
        }
    }
    let data = data.map(PathBuf::from);
    match command.as_str() {
        "setup" => Some(Command::Setup(setup::Arguments {
            url: url?.into_string().ok()?,
            name: name?.into_string().ok()?,
            folder: folder?.into(),
            data: data.or_else(|| default.map(Path::to_path_buf))?,
            family,
        })),
        "run" => Some(Command::Run { data: data? }),
        _ => None,
    }
}

fn main() -> ExitCode {
    // panic の message には、道や名前が入ることがある。場所だけを出す
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map_or_else(String::new, |l| format!("（{}:{}）", l.file(), l.line()));
        eprintln!("eisdrive: 内部の異常{at}");
    }));
    let home = home();
    let default = default_data(home.as_deref());
    let Some(command) = parse(std::env::args_os().skip(1), default.as_deref()) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let done = match command {
        Command::Setup(arguments) => setup::setup(&arguments, default.as_ref() == Some(&arguments.data)),
        Command::Run { data } => run(data, home.as_deref()),
        Command::Open => open(home.as_deref()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("eisdrive: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
fn run(data: PathBuf, home: Option<&Path>) -> Result<(), String> {
    mac::run(data, home)
}

#[cfg(target_os = "macos")]
fn open(home: Option<&Path>) -> Result<(), String> {
    mac::open(home)
}

#[cfg(not(target_os = "macos"))]
fn run(_: PathBuf, _: Option<&Path>) -> Result<(), String> {
    Err("run は、いまは Mac だけで動きます".into())
}

#[cfg(not(target_os = "macos"))]
fn open(_: Option<&Path>) -> Result<(), String> {
    Err(format!("run は、いまは Mac だけで動きます\n{USAGE}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(words: &str) -> Option<Command> {
        parse(words.split(' ').map(OsString::from), None)
    }

    #[test]
    fn 引数なしと_省いたデータのフォルダ() {
        let default = default_data(Some(Path::new("/h"))).unwrap();
        assert_eq!(default, Path::new("/h/Library/Application Support/eisdrive"));
        let with = |words: &[&str]| parse(words.iter().map(OsString::from), Some(&default));
        assert_eq!(with(&[]), Some(Command::Open));
        let Some(Command::Setup(arguments)) = with(&["setup", "--url", "u", "--name", "n", "--folder", "/f"]) else {
            panic!("setup にならない");
        };
        assert_eq!(arguments.data, default);
        // run は、--data を省けない
        assert_eq!(with(&["run"]), None);
    }

    #[test]
    fn 引数() {
        assert_eq!(parsed("run --data /d"), Some(Command::Run { data: "/d".into() }));
        let want = setup::Arguments { url: "u".into(), name: "n".into(), folder: "/f".into(), data: "/d".into(), family: false };
        assert_eq!(parsed("setup --url u --name n --folder /f --data /d"), Some(Command::Setup(want.clone())));
        let family = setup::Arguments { family: true, ..want };
        assert_eq!(parsed("setup --family --data /d --folder /f --name n --url u"), Some(Command::Setup(family)));
        // 登録番号は、引数で受けない
        for bad in [
            "",
            "run",
            "run --data",
            "run --data /d --data /e",
            "run --data /d --family",
            "setup --url u --name n --folder /f",
            "setup --url u --name n --folder /f --data /d --code 1",
            "setup --url u --name n --folder /f --data /d 123456",
            "other --data /d",
        ] {
            assert_eq!(parsed(bad), None, "{bad}");
        }
    }
}

#![forbid(unsafe_code)]

use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::process::ExitCode;

use eiscloud::accounts;
use eiscloud::db::{Db, Error, Real};
use eiscloud::files::Files;
use eiscloud::http;
use eiscloud::json::length;
use eiscloud::protocol::{NAME_CHARS, is_person_id};

const USAGE: &str = "使い方: eiscloud <コマンド>

  serve                                サーバーを動かす
  person add <名前> [--admin] [--id ID] 人を足す（--admin は、番号の発行と端末の管理ができる持ち主）
  person list                          人の一覧
  code <人のID>                        端末の登録番号を発行する（10分間、1回だけ使える）
  device list                          端末の一覧
  device remove <端末のID>             端末を外す

環境変数
  EISCLOUD_DB    データベースの場所（既定 ./data/eiscloud.db）
  EISCLOUD_HOST  待ち受ける場所（既定 127.0.0.1）
  EISCLOUD_PORT  ポート（既定 8787）
  EISCLOUD_FILES     預かったファイルを置くフォルダ（既定は、データベースと同じ場所の eiscloud.files）
  EISCLOUD_FILES_GB  ファイルを全部で何 GB まで預かるか（既定 30）
  EISCLOUD_FREE_GB   ディスクの空きが、これより少なくなるなら預からない（既定 5）";

struct Args {
    words: Vec<String>,
    admin: bool,
    id: Option<String>,
}
/// 知らないオプションや、値の足りないオプションがあれば None
fn parse(args: impl Iterator<Item = String>) -> Option<Args> {
    let mut out = Args { words: Vec::new(), admin: false, id: None };
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => out.words.extend(args.by_ref()),
            "--admin" => out.admin = true,
            "--id" => out.id = Some(args.next().filter(|v| !v.starts_with('-'))?),
            _ => match arg.strip_prefix("--id=") {
                Some(id) => out.id = Some(id.into()),
                None if arg.starts_with('-') && arg != "-" => return None,
                None => out.words.push(arg),
            },
        }
    }
    Some(out)
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.into())
}

/// 1 GB は 10 億バイト。1.5 のような書き方もできる
fn gigabytes(name: &str, default: &str) -> Result<i64, String> {
    let n: f64 = env(name, default).parse().map_err(|_| format!("{name} が正しくありません"))?;
    if !(0.0..=1e6).contains(&n) {
        return Err(format!("{name} が正しくありません"));
    }
    Ok((n * 1e9).round() as i64)
}

fn serve(db: String) -> Result<(), String> {
    let beside = Path::new(&db).with_extension("files");
    let dir = env("EISCLOUD_FILES", &beside.to_string_lossy());
    let files = Files::new(dir.into(), gigabytes("EISCLOUD_FILES_GB", "30")?, gigabytes("EISCLOUD_FREE_GB", "5")?);
    let host = env("EISCLOUD_HOST", "127.0.0.1");
    let port = env("EISCLOUD_PORT", "8787").parse().map_err(|_| "EISCLOUD_PORT が正しくありません")?;
    // ディスクの読み書きをするスレッドは、4本まで
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(4).build().map_err(|e| e.to_string())?;
    let done = runtime.block_on(http::run(db, files, &host, port, http::signal()));
    // 5秒待っても終わらなかった接続は、ここで切る
    runtime.shutdown_background();
    done
}

fn run() -> Result<(), String> {
    let args = parse(std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned())).ok_or(USAGE)?;
    let db = env("EISCLOUD_DB", "data/eiscloud.db");
    if let Some(dir) = Path::new(&db).parent().filter(|d| !d.as_os_str().is_empty()) {
        // ほかの利用者に読めない形で作る
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
    }
    let failed = |e: Error| format!("データベースを使えません（{}）", e.kind());
    // サーバーが動いている間に使ってもよいように、世代を進めない開き方をする
    let open = || Db::open(&db).map_err(failed);

    let words: Vec<&str> = args.words.iter().map(String::as_str).filter(|w| !w.is_empty()).collect();
    match words[..] {
        ["serve", ..] => return serve(db),
        ["person", "add", name, ..] => {
            if length(name) > NAME_CHARS {
                return Err("名前が長すぎます".into());
            }
            if args.id.as_ref().is_some_and(|id| !is_person_id(id)) {
                return Err("ID の形が正しくありません".into());
            }
            println!("{}", accounts::add_person(&open()?, &Real, name, args.admin, args.id.as_deref()).map_err(failed)?);
        }
        ["person", "list", ..] => {
            for p in accounts::people(&open()?).map_err(failed)? {
                println!("{}\t{}{}", p.id, p.name, if p.admin { "\t持ち主" } else { "" });
            }
        }
        ["code", person, ..] => {
            let code = accounts::issue_code(&open()?, &Real, person).map_err(failed)?;
            println!("{}", code.ok_or("その ID の人はいません")?.code);
        }
        ["device", "list", ..] => {
            for d in accounts::devices(&open()?, None).map_err(failed)? {
                println!("{}\t{}\t{}", d.id, d.person, d.name);
            }
        }
        ["device", "remove", device, ..] => {
            if !accounts::remove_device(&open()?, device, None).map_err(failed)? {
                return Err("その ID の端末はありません".into());
            }
            println!("外しました");
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    // panic の message にも、預かったデータの切れ端が入ることがあるので、場所だけを書く
    std::panic::set_hook(Box::new(|info| {
        if let Some(at) = info.location() {
            eprintln!("panic {}:{}", at.file(), at.line());
        }
    }));
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

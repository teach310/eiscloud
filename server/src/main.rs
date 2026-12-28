#![forbid(unsafe_code)]

use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use eiscloud::accounts;
use eiscloud::backup::{self, Failed, Home, Report, Rules};
use eiscloud::db::{Db, Error, Outside, Real};
use eiscloud::files::Files;
use eiscloud::http;
use eiscloud::json::length;
use eiscloud::protocol::{NAME_CHARS, PART_BYTES, is_person_id};
use eiscloud::shelf::Folder;

const USAGE: &str = "使い方: eiscloud <コマンド>

  serve                                サーバーを動かす
  person add <名前> [--admin] [--id ID] 人を足す（--admin は、番号の発行と端末の管理ができる持ち主）
                                       （--id は、作り直したサーバーで、端末を全部なくした人を引き継ぐときだけ）
  person cancel <人のID>               --id で足したのを取り消す（まだどの端末もつないでいないときだけ）
  person list                          人の一覧
  code <人のID>                        端末の登録番号を発行する（10分間、1回だけ使える）
  rebuild <名前> [--admin]             控えなしで作り直したサーバーに、前の端末から人を戻す番号を発行する（1人に1回）
  device list                          端末の一覧
  device remove <端末のID>             端末を外す

  backup <フォルダ> [--new]            控えを取る。サーバーは動かしたままでよい（--new は、はじめての場所のとき）
  backups <フォルダ>                   控えの一覧
  check <フォルダ> [時点]              控えを全部読んで確認する（時点を省くと、一番新しいもの）
  restore <フォルダ> [時点]            控えから戻す。サーバーは止めておく。いまのデータは消さずに、横へよける
                                       （--lacking は、控えで壊れているファイルがあっても、その中身なしで戻す）

環境変数
  EISCLOUD_DB    データベースの場所（既定 ./data/eiscloud.db）
  EISCLOUD_HOST  待ち受ける場所（既定 127.0.0.1）
  EISCLOUD_PORT  ポート（既定 8787）
  EISCLOUD_FILES     預かったファイルを置くフォルダ（既定は、データベースと同じ場所の eiscloud.files）
  EISCLOUD_FILES_GB  ファイルを全部で何 GB まで預かるか（既定 30）
  EISCLOUD_FREE_GB   ディスクの空きが、これより少なくなるなら預からない（既定 5）
  EISCLOUD_BACKUP_GB     控えを全部で何 GB まで置くか（既定 45）
  EISCLOUD_BACKUP_DAYS   日ごとの控えを残す数（既定 7）
  EISCLOUD_BACKUP_WEEKS  それより前の、週ごとの控えを残す数（既定 4）
  EISCLOUD_BACKUP_STALL  控えを取るのが、この秒数だけ少しも進まなければ、失敗にする（既定 600）";

struct Args {
    words: Vec<String>,
    admin: bool,
    new: bool,
    lacking: bool,
    id: Option<String>,
}
/// 知らないオプションや、値の足りないオプションがあれば None
fn parse(args: impl Iterator<Item = String>) -> Option<Args> {
    let mut out = Args { words: Vec::new(), admin: false, new: false, lacking: false, id: None };
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => out.words.extend(args.by_ref()),
            "--admin" => out.admin = true,
            "--new" => out.new = true,
            "--lacking" => out.lacking = true,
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

fn number(name: &str, default: &str) -> Result<u64, String> {
    env(name, default).parse().map_err(|_| format!("{name} が正しくありません"))
}
fn files_dir(db: &str) -> PathBuf {
    env("EISCLOUD_FILES", &Path::new(db).with_extension("files").to_string_lossy()).into()
}

/// サーバーのデータの場所を使う
fn at_home<T>(db: &str, moved: &Arc<AtomicU64>, run: impl FnOnce(&Home<'_>) -> T) -> T {
    let db = Path::new(db);
    let parent = db.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let (dir, files) = (Folder::new(parent, moved.clone()), Folder::new(&files_dir(&db.to_string_lossy()), moved.clone()));
    run(&Home { db, dir: &dir, files: &files, part: PART_BYTES.unsigned_abs() })
}
/// 返したものを捨てるか、プロセスが終わるまで、場所を取っておく。ほかの人とぶつかれば None
fn hold(path: &str, alone: bool) -> Result<Option<File>, String> {
    let file = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(path);
    let file = file.map_err(|e| format!("データの場所を使えません（{:?}）", e.kind()))?;
    match if alone { file.try_lock() } else { file.try_lock_shared() } {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(format!("データの場所を使えません（{:?}）", e.kind())),
    }
}
/// データベースを使う前に呼ぶ。返したものを持っている間は、戻すことができない。前に戻す途中で止まっていたら、続きをする
fn enter(db: &str) -> Result<File, String> {
    let lock = format!("{db}.lock");
    let moved = Arc::default();
    loop {
        let shared = hold(&lock, false)?.ok_or("控えから戻している途中です")?;
        if at_home(db, &moved, backup::pending).map_err(trouble)?.is_none() {
            return Ok(shared);
        }
        drop(shared);
        let _alone =
            hold(&lock, true)?.ok_or("控えから戻す途中で止まっています。ほかの eiscloud を止めてから、もう一度動かしてください")?;
        at_home(db, &moved, backup::finish).map_err(trouble)?;
    }
}
fn lacking(count: usize) -> String {
    format!("取ったときに、サーバーの側で中身がないか壊れていて、入っていないファイルが {count} 個あります")
}
fn newer(count: usize) -> String {
    format!("これは、一番新しい控えではないかもしれません。ほかに、壊れているか、読めなかったものが {count} 個あります")
}
fn trouble(Failed(kind): Failed) -> String {
    let why = match kind.as_str() {
        "no_backup" => "その控えはありません",
        "damaged_database" => "控えのデータベースが壊れています。別の時点を選んでください",
        "damaged_files" => "控えのファイルに壊れたものがあります。別の時点を選ぶか、--lacking を付けて、その中身なしで戻してください",
        "unread" => "控えを読めませんでした。壊れているとは限らないので、もう一度試してください",
        "server:StorageFull" => "戻す場所の空きが足りません",
        _ => return format!("できませんでした（{kind}）"),
    };
    why.into()
}

/// 結果の1行を出す。控えができて、壊れたものもなければ true
fn take(db: String, to: PathBuf, new: bool) -> Result<bool, String> {
    let limit = gigabytes("EISCLOUD_BACKUP_GB", "45")?.unsigned_abs();
    let count = |name, default| number(name, default).map(|n| usize::try_from(n).unwrap_or(usize::MAX));
    let (days, weeks) = (count("EISCLOUD_BACKUP_DAYS", "7")?, count("EISCLOUD_BACKUP_WEEKS", "4")?);
    let stall = Duration::from_secs(number("EISCLOUD_BACKUP_STALL", "600")?.max(1));
    let moved: Arc<AtomicU64> = Arc::default();
    let failed = |kind: &str| {
        let last_ok = at_home(&db, &moved, backup::last_ok);
        Report { error: Some(kind.into()), at: Real.now(), last_ok, ..Report::default() }
    };
    let report = match hold(&format!("{db}.backup.lock"), true)? {
        None => failed("running"),
        Some(_alone) => {
            // つないだ先が止まると、読み書きがいつまでも返らない。別のスレッドでして、待つのをやめられるようにする
            let (done, wait) = channel();
            let (path, at) = (db.clone(), moved.clone());
            let work = move || {
                let to = Folder::new(&to, at.clone());
                let report = at_home(&path, &at, |home| backup::backup(home, &to, &Rules { limit, days, weeks, new }, &Real));
                let _ = done.send(report);
            };
            std::thread::Builder::new().spawn(work).map_err(|e| e.to_string())?;
            let mut seen = 0;
            loop {
                match wait.recv_timeout(stall) {
                    Ok(report) => break report,
                    Err(RecvTimeoutError::Disconnected) => break failed("panic"),
                    Err(RecvTimeoutError::Timeout) => match moved.load(Ordering::Relaxed) {
                        now if now == seen => break failed("stalled"),
                        now => seen = now,
                    },
                }
            }
        }
    };
    println!("{}", report.json());
    Ok(report.ok)
}
fn size(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

fn serve(db: String) -> Result<(), String> {
    let files = Files::new(files_dir(&db), gigabytes("EISCLOUD_FILES_GB", "30")?, gigabytes("EISCLOUD_FREE_GB", "5")?);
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
    let words: Vec<&str> = args.words.iter().map(String::as_str).filter(|w| !w.is_empty()).collect();
    let shelf = |to: &str| Folder::new(Path::new(to), Arc::default());
    // サーバーのデータを使わないもの
    match words[..] {
        ["backups", to, ..] => {
            let list = backup::list(&shelf(to)).map_err(trouble)?;
            for e in list.all {
                let note = if e.lacking == 0 { String::new() } else { format!("\t{}", lacking(e.lacking)) };
                println!("{}\tファイル {} 個\t{}{note}", e.name, e.files, size(e.bytes));
            }
            return match (list.damaged, list.unread) {
                (0, 0) => Ok(()),
                (damaged, 0) => Err(format!("ほかに、一覧が壊れているものが {damaged} 個あります")),
                (damaged, unread) => Err(format!("ほかに、一覧が壊れているものが {damaged} 個、読めなかったものが {unread} 個あります")),
            };
        }
        ["check", to, ref name @ ..] => {
            let c = backup::check(&shelf(to), name.first().copied(), PART_BYTES.unsigned_abs()).map_err(trouble)?;
            if c.bad_db || c.bad > 0 {
                let db = if c.bad_db { "データベース、" } else { "" };
                return Err(format!("{} は壊れています（{db}ファイル {} 個のうち {} 個）", c.name, c.files, c.bad));
            }
            if c.unread > 0 {
                return Err(format!(
                    "{} は、確認できませんでした。読めないものが {} 個あります。壊れているとは限らないので、もう一度試してください",
                    c.name, c.unread
                ));
            }
            println!("{} は、全部読めて、中身も合っています（ファイル {} 個）", c.name, c.files);
            if c.lacking > 0 {
                println!("{}", lacking(c.lacking));
            }
            return if c.newer == 0 { Ok(()) } else { Err(newer(c.newer)) };
        }
        // 使い方が違うだけなら、何も作らない
        ["serve", ..]
        | ["person", "add" | "cancel", _, ..]
        | ["person" | "device", "list", ..]
        | ["device", "remove", _, ..]
        | ["code" | "rebuild" | "backup" | "restore", _, ..] => {}
        _ => return Err(USAGE.into()),
    }
    if let Some(dir) = Path::new(&db).parent().filter(|d| !d.as_os_str().is_empty()) {
        // ほかの利用者に読めない形で作る
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
    }
    let failed = |e: Error| format!("データベースを使えません（{}）", e.kind());
    // サーバーが動いている間に使ってもよいように、世代を進めない開き方をする
    let open = || Db::open(&db).map_err(failed);

    if let ["restore", to, ref name @ ..] = words[..] {
        let _alone =
            hold(&format!("{db}.lock"), true)?.ok_or("サーバーか、ほかの eiscloud が動いています。止めてから、もう一度動かしてください")?;
        let done = at_home(&db, &Arc::default(), |home| backup::restore(home, &shelf(to), name.first().copied(), args.lacking, &Real));
        let done = done.map_err(trouble)?;
        println!("{} に戻しました（ファイル {} 個、うち中身のないもの {} 個）", done.name, done.files, done.lacking);
        if done.newer > 0 {
            println!("{}", newer(done.newer));
        }
        if let Some(before) = done.before {
            println!(
                "前のデータは、データベースの横の *{before} と、ファイルのフォルダの {} にあります。要らなくなったら消してください",
                &before[1..]
            );
        }
        return Ok(());
    }
    let _here = enter(&db)?;
    match words[..] {
        ["serve", ..] => return serve(db),
        ["backup", to, ..] => return if take(db.clone(), to.into(), args.new)? { Ok(()) } else { Err(String::new()) },
        ["person", "add", name, ..] => {
            if length(name) > NAME_CHARS {
                return Err("名前が長すぎます".into());
            }
            if args.id.as_ref().is_some_and(|id| !is_person_id(id)) {
                return Err("ID の形が正しくありません".into());
            }
            let id = accounts::add_person(&open()?, &Real, name, args.admin, args.id.as_deref()).map_err(failed)?;
            println!("{}", id.ok_or("その ID の人は、もういます。2台目からの端末なら、code で番号を出してください")?);
        }
        ["person", "cancel", person, ..] => {
            if !accounts::cancel_person(&open()?, person).map_err(failed)? {
                return Err("取り消せません。--id で足して、まだどの端末もつないでいない人だけを取り消せます".into());
            }
            println!("取り消しました");
        }
        ["person", "list", ..] => {
            for p in accounts::people(&open()?).map_err(failed)? {
                let name = if p.waiting { "（まだつないでいない人）" } else { &p.name };
                println!("{}\t{name}{}", p.id, if p.admin { "\t持ち主" } else { "" });
            }
        }
        ["code", person, ..] => {
            let code = accounts::issue_code(&open()?, &Real, person).map_err(failed)?;
            println!("{}", code.ok_or("その ID の人はいません")?.code);
        }
        ["rebuild", name, ..] => {
            if length(name) > NAME_CHARS {
                return Err("名前が長すぎます".into());
            }
            println!("{}", accounts::issue_rebuild(&open()?, &Real, name, args.admin).map_err(failed)?.code);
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
            // 控えの結果は、もう1行で出してある
            if !message.is_empty() {
                eprintln!("{message}");
            }
            ExitCode::FAILURE
        }
    }
}

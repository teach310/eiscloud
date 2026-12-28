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
use eiscloud::backup::{self, Failed, Home, Report, Rules, Vault};
use eiscloud::db::{Db, Error, Outside, Real};
use eiscloud::disk::{Disk, alone};
use eiscloud::files::{self, Files};
use eiscloud::http;
use eiscloud::json::length;
use eiscloud::key;
use eiscloud::log::iso;
use eiscloud::protocol::{NAME_CHARS, PART_BYTES, is_person_id};
use eiscloud::seal::{Key, Keys};
use eiscloud::shelf::{Folder, Guarded, Odd};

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
                                       （backups、check、restore の鍵は、EISCLOUD_BACKUP_KEY のファイル、
                                       --key-file <ファイル>、--key-stdin のどれかで渡す）

  backup-key new                       控えの鍵を作る。画面には出さない
  backup-key show                      控えの鍵を端末の画面に出す。写したら Enter で消す
  backup-key check <フォルダ>          写して保存した鍵を打ち、その控えを本当に開けるか確認する

  waiting                              控えから戻したあと、使う件を待っているファイルの量と期限
  waiting drop --yes                   待っているファイルを、期限より前に消す

環境変数
  EISCLOUD_DB    データベースの場所（既定 ./data/eiscloud.db）
  EISCLOUD_HOST  待ち受ける場所（既定 127.0.0.1）
  EISCLOUD_PORT  ポート（既定 8787）
  EISCLOUD_FILES     預かったファイルを置くフォルダ（既定は、データベースと同じ場所の eiscloud.files）
  EISCLOUD_FILES_GB  ファイルを全部で何 GB まで預かるか（既定 30）
  EISCLOUD_FREE_GB   ディスクの空きが、これより少なくなるなら預からない（既定 5）
  EISCLOUD_BACKUP_KEY    控えの鍵のファイル。データと控えのフォルダの外に置く（既定はない）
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
    key_file: Option<String>,
    key_stdin: bool,
    yes: bool,
}
/// 知らないオプションや、値の足りないオプションがあれば None
fn parse(args: impl Iterator<Item = String>) -> Option<Args> {
    let mut out =
        Args { words: Vec::new(), admin: false, new: false, lacking: false, id: None, key_file: None, key_stdin: false, yes: false };
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => out.words.extend(args.by_ref()),
            "--admin" => out.admin = true,
            "--new" => out.new = true,
            "--lacking" => out.lacking = true,
            "--key-stdin" => out.key_stdin = true,
            "--key-file" => out.key_file = Some(args.next().filter(|v| !v.starts_with('-'))?),
            "--yes" => out.yes = true,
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

/// サーバーの機械に置いてある、控えの鍵の場所
fn key_path() -> Option<PathBuf> {
    std::env::var_os("EISCLOUD_BACKUP_KEY").filter(|v| !v.is_empty()).map(PathBuf::from)
}
/// この機械で控えに使う鍵。データの場所に置いてあれば使わない
fn own_key(db: &str) -> backup::Result<Key> {
    key::read(key_path().as_deref(), &[&data_dir(db), &files_dir(db)])
}
/// この機械の鍵を、控えと同じ場所に置いていないか
fn apart(to: &Guarded) -> backup::Result<()> {
    match key_path().map_or(Ok(false), |key| to.holds(&key)) {
        Ok(false) => Ok(()),
        Ok(true) => Err(Failed::new("key_place")),
        Err(e) => Err(Failed::new(&format!("key:{:?}", e.kind()))),
    }
}
/// 控えのフォルダを、読むために開く。サーバーのない機械でも開けるように、データのフォルダは、あるときだけ比べる
fn opened(db: &str, to: &str) -> backup::Result<Guarded> {
    let data = [data_dir(db), files_dir(db)];
    let data: Vec<&Path> = data.iter().map(PathBuf::as_path).filter(|dir| dir.exists()).collect();
    backup::open(Path::new(to), &data, Arc::default())
}
fn data_dir(db: &str) -> PathBuf {
    Path::new(db).parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).into()
}

/// サーバーのデータの場所を使う
fn at_home<T>(db: &str, moved: &Arc<AtomicU64>, run: impl FnOnce(&Home<'_>) -> T) -> T {
    let (dir, files) = (Folder::new(&data_dir(db), moved.clone()), Folder::new(&files_dir(db), moved.clone()));
    run(&Home { db: Path::new(db), dir: &dir, files: &files, part: PART_BYTES.unsigned_abs() })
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
fn later(name: &str, later: &str) -> String {
    format!(
        "{name} は、取った順で一番新しい控えですが、日時は {later} のほうがあとです。時計がずれていたか、控えのフォルダを、だれかが変えたのかもしれません。{later} のほうを使うなら、時点に指定してください"
    )
}
/// 控えのフォルダにあった、見慣れないもの。取り除けるように、何がどこにあるかを言う
fn strange(odd: &Odd) -> String {
    let kind = match odd.kind {
        "link" => "リンク",
        "folder" => "フォルダ",
        "file" => "ファイル",
        "pipe" => "名前付きパイプ",
        _ => "控えが作らないもの",
    };
    format!(
        "控えのフォルダの {} が、{kind}になっています。控えが作ったものではありません。リンクの先は読み書きせず、控えも消していません。それを取り除くか、控えのフォルダの外へ移してから、もう一度動かしてください。元のものが見つからず、控えのファイルが足りなくなったら、別の時点を選ぶか、--lacking を付けて戻せます",
        odd.path
    )
}
fn trouble(Failed(kind, odd): Failed) -> String {
    if let Some(odd) = odd {
        return strange(&odd);
    }
    let why = match kind.as_str() {
        "backup_place" => {
            "控えのフォルダが、サーバーのデータのフォルダと同じか、その中か、その外側です。サーバーのデータを消さないように、使いません。離れた場所を指定してください"
        }
        "no_backup" => "その控えはありません",
        "damaged_database" => "控えのデータベースが壊れています。別の時点を選んでください",
        "damaged_files" => "控えのファイルに壊れたものがあります。別の時点を選ぶか、--lacking を付けて、その中身なしで戻してください",
        "unread" => "控えを読めませんでした。壊れているとは限らないので、もう一度試してください",
        "damaged_list" => "控えの一覧が壊れています。別の時点を選んでください",
        "damaged_mark" => {
            "フォルダの印（eiscloud-backup）が壊れているか、ありません。開ける控えもないので、鍵が違うのか、控えが壊れているのかは分かりません"
        }
        "other_key" => "この控えの鍵ではありません。この控えを取ったときの鍵を使ってください",
        "no_key" => "鍵のファイルがありません。EISCLOUD_BACKUP_KEY か --key-file で場所を指定するか、--key-stdin で渡してください",
        "key_shape" => "鍵の形が違います。文字が足りないか、多いか、使わない文字があります（4文字の組が14個）",
        "key_typo" => "鍵の文字に打ち間違いがあります",
        "key_permission" => "鍵のファイルを、ほかの利用者も読めます。chmod 600 で、自分だけが読めるようにしてください",
        "key_place" => "鍵のファイルが、データか控えのフォルダの中にあります。外に置いてください",
        "key_exists" => "鍵のファイルは、もうあります。上書きはしません",
        "not_terminal" => "鍵は、端末の画面にだけ出します。ファイルやほかのコマンドには渡せません",
        "cancelled" => "やめました",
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
    let refused = |why: Failed| {
        let last_ok = at_home(&db, &moved, backup::last_ok);
        let mut report = Report { at: Real.now(), last_ok, ..Report::default() };
        report.fail(why);
        report
    };
    let failed = |kind: &str| refused(Failed::new(kind));
    let report = match hold(&format!("{db}.backup.lock"), true)? {
        None => failed("running"),
        Some(_alone) => {
            // 鍵がなければ、暗号にせずに書くことはしない
            let keys = match own_key(&db) {
                Ok(key) => Keys::new(&key),
                Err(why) => {
                    println!("{}", refused(why).json());
                    return Ok(false);
                }
            };
            // つないだ先が止まると、読み書きがいつまでも返らない。別のスレッドでして、待つのをやめられるようにする
            let (done, wait) = channel();
            let (path, at) = (db.clone(), moved.clone());
            let work = move || {
                let to = backup::open(&to, &[&data_dir(&path), &files_dir(&path)], at.clone()).and_then(|to| apart(&to).map(|()| to));
                let report = to.map(|to| {
                    at_home(&path, &at, |home| {
                        let vault = Vault { shelf: &to, keys: &keys, part: home.part };
                        backup::backup(home, &vault, &Rules { limit, days, weeks, new }, &Real)
                    })
                });
                let _ = done.send(report);
            };
            std::thread::Builder::new().spawn(work).map_err(|e| e.to_string())?;
            let mut seen = 0;
            loop {
                match wait.recv_timeout(stall) {
                    Ok(Ok(report)) => break report,
                    // 置き場所が、つながっていないだけかもしれない
                    Ok(Err(Failed(kind, _))) if kind == "backup:NotFound" && !new => break failed("not_prepared"),
                    Ok(Err(why)) => break refused(why),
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

/// 人が写して保存した鍵で、控えを開けるか。この機械の鍵と同じものを、人が端末で打ったときだけ、確認した時刻を残す
fn check_key(db: &str, to: &str, args: &Args) -> Result<(), String> {
    let (key, typed) = match &args.key_file {
        Some(_) if args.key_stdin => return Err(USAGE.into()),
        Some(path) => key::read_file(Path::new(path)).map(|key| (key, false)),
        None => key::ask(),
    }
    .map_err(trouble)?;
    let keys = Keys::new(&key);
    let shelf = opened(db, to).map_err(trouble)?;
    let c = backup::check(&Vault { shelf: &shelf, keys: &keys, part: PART_BYTES.unsigned_abs() }, None, false).map_err(trouble)?;
    if c.unread > 0 {
        return Err(trouble(Failed::new("unread")));
    }
    if c.bad_db {
        return Err(format!("鍵は合っていますが、{} のデータベースが壊れています", c.name));
    }
    println!("この鍵で、控え {} の一覧とデータベースを開けました", c.name);
    if c.bad_mark || c.newer > 0 {
        return Err("鍵は合っていますが、控えに壊れているか読めないものがあります。check で確認してください".into());
    }
    if !typed {
        println!("端末で打った鍵ではないので、確認したことは記録しません");
    } else if own_key(db).is_ok_and(|own| Keys::new(&own).id == keys.id) && apart(&shelf).is_ok() {
        at_home(db, &Arc::default(), |home| backup::key_is_ok(home, &keys, Real.now())).map_err(trouble)?;
        println!("確認したことを記録しました。backup の結果の keyChecked に出ます");
    } else {
        println!("この機械で控えに使っている鍵ではないので、確認したことは記録しません");
    }
    Ok(())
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
    // 控えのフォルダと、それを開ける鍵。鍵は、人が渡したものか、この機械に置いてあるもの
    let opening = |open: &dyn Fn() -> backup::Result<Guarded>| -> Result<(Guarded, Keys), String> {
        let key = match &args.key_file {
            Some(_) if args.key_stdin => return Err(USAGE.into()),
            Some(path) => key::read_file(Path::new(path)),
            None if args.key_stdin => key::ask().map(|(key, _)| key),
            None => own_key(&db),
        };
        let keys = Keys::new(&key.map_err(trouble)?);
        let to = open().map_err(trouble)?;
        if args.key_file.is_none() && !args.key_stdin {
            apart(&to).map_err(trouble)?;
        }
        Ok((to, keys))
    };
    const PART: u64 = PART_BYTES.unsigned_abs();
    let bad_mark = || {
        Err("フォルダの印（eiscloud-backup）が壊れているか、ありません。控えは開けますが、この場所にはもう控えを取れません。新しい場所に取り直してください".into())
    };
    // サーバーのデータを使わないもの
    match words[..] {
        ["backups", to, ..] => {
            let (to, keys) = opening(&|| opened(&db, to))?;
            let list = backup::list(&Vault { shelf: &to, keys: &keys, part: PART }).map_err(trouble)?;
            let names: Vec<String> = list.all.iter().map(|e| e.name.clone()).collect();
            for e in list.all {
                let note = if e.lacking == 0 { String::new() } else { format!("\t{}", lacking(e.lacking)) };
                println!("{}\tファイル {} 個\t{}{note}", e.name, e.files, size(e.bytes));
            }
            // 名前は日時なので、取った順なら、新しいものから並ぶ
            if !names.is_sorted_by(|a, b| a > b) {
                println!(
                    "取った順（上ほど新しい）と、日時の順が合いません。時計がずれていたか、控えのフォルダを、だれかが変えたのかもしれません"
                );
            }
            return match (list.damaged, list.unread) {
                (0, 0) if list.bad_mark => bad_mark(),
                (0, 0) => Ok(()),
                (damaged, 0) => Err(format!("ほかに、一覧が壊れているものが {damaged} 個あります")),
                (damaged, unread) => Err(format!("ほかに、一覧が壊れているものが {damaged} 個、読めなかったものが {unread} 個あります")),
            };
        }
        ["check", to, ref name @ ..] => {
            let (to, keys) = opening(&|| opened(&db, to))?;
            let c = backup::check(&Vault { shelf: &to, keys: &keys, part: PART }, name.first().copied(), true).map_err(trouble)?;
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
            if let Some(name) = &c.later {
                println!("{}", later(&c.name, name));
            }
            return if c.newer > 0 {
                Err(newer(c.newer))
            } else if c.bad_mark {
                bad_mark()
            } else {
                Ok(())
            };
        }
        ["backup-key", "new"] => {
            let path = key_path().ok_or("EISCLOUD_BACKUP_KEY に、鍵のファイルを置く場所を指定してください")?;
            key::create(&path, &[&data_dir(&db), &files_dir(&db)]).map_err(trouble)?;
            println!(
                "鍵を作りました。サーバーが壊れると、このファイルも失われます。backup-key show で画面に出し、パスワード管理アプリに写してください"
            );
            return Ok(());
        }
        ["backup-key", "show"] => return own_key(&db).and_then(|k| key::show(&k)).map_err(trouble),
        ["backup-key", "check", to] => return check_key(&db, to, &args),
        // 使い方が違うだけなら、何も作らない
        ["serve", ..]
        | ["person", "add" | "cancel", _, ..]
        | ["person" | "device", "list", ..]
        | ["device", "remove", _, ..]
        | ["waiting"]
        | ["waiting", "drop"]
        | ["code" | "rebuild" | "backup" | "restore", _, ..] => {}
        _ => return Err(USAGE.into()),
    }
    // データのフォルダがまだなければ、作る前に、作ることになる場所と比べる
    let from = match words[..] {
        ["restore", to, ..] => Some(opening(&|| backup::open(Path::new(to), &[&data_dir(&db), &files_dir(&db)], Arc::default()))?),
        _ => None,
    };
    if let Some(dir) = Path::new(&db).parent().filter(|d| !d.as_os_str().is_empty()) {
        // ほかの利用者に読めない形で作る
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
    }
    let failed = |e: Error| format!("データベースを使えません（{}）", e.kind());
    // サーバーが動いている間に使ってもよいように、世代を進めない開き方をする
    let open = || Db::open(&db).map_err(failed);

    if let (["restore", _, name @ ..], Some((to, keys))) = (&words[..], from) {
        let _alone =
            hold(&format!("{db}.lock"), true)?.ok_or("サーバーか、ほかの eiscloud が動いています。止めてから、もう一度動かしてください")?;
        let done = at_home(&db, &Arc::default(), |home| {
            backup::restore(home, &Vault { shelf: &to, keys: &keys, part: PART }, name.first().copied(), args.lacking, &Real)
        });
        let done = done.map_err(trouble)?;
        println!("{} に戻しました（ファイル {} 個、うち中身のないもの {} 個）", done.name, done.files, done.lacking);
        if done.newer > 0 {
            println!("{}", newer(done.newer));
        }
        if let Some(name) = &done.later {
            println!("{}", later(&done.name, name));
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
        ["waiting", ref rest @ ..] => {
            let busy = || println!("サーバーが起動しているところなので、終わるのを待っています");
            let _alone = if rest.is_empty() { None } else { Some(alone(&db, busy).map_err(|e| failed(e.into()))?) };
            let base = open()?;
            if files::uncounted(&base).map_err(failed)? {
                return Err("控えから戻したあと、まだサーバーを動かしていないので、待っているファイルを数えていません。サーバーを1度動かしてから、もう一度見てください".into());
            }
            let found = files::waiting(&base, Real.now()).map_err(failed)?;
            let Some(until) = found.until else {
                println!("待っているファイルはありません");
                return Ok(());
            };
            println!("控えから戻したあと、使う件を待っているファイルが {} 個、{} あります", found.files, size(found.bytes.unsigned_abs()));
            println!("一番早い期限は {}（UTC）です。それまでに、使う件を持っている端末がつなげば、元どおり使えます", &iso(until)[..10]);
            if rest.is_empty() {
                return Ok(());
            }
            if !args.yes {
                return Err("消していません。長くつないでいない端末だけが使う件を持っていると、中身は二度と戻りません。消すなら --yes を付けてください".into());
            }
            let disk = Disk::open(&files_dir(&db)).map_err(|e| failed(e.into()))?;
            let (gone, bytes) = files::drop_waiting(&base, &disk, Real.now()).map_err(failed)?;
            println!("{gone} 個、{} を消しました", size(bytes.unsigned_abs()));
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

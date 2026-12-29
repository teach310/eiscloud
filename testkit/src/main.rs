//! 試験用の入口。サーバーの中（時刻、ID の乱数、データベース）を、試験の側から直接さわる。
//! 本番用の実行ファイル（eiscloud）とは別の実行ファイルなので、本番には入らない。
//!
//! 標準入力で1つ受けるたびに、標準出力に1つ返す。どちらも、長さ2つ（リトルエンディアンの u32）のあとに中身が続く。
//! - 受ける形: 見出しの長さ、本文の長さ、見出し（JSON）、本文
//! - 返す形: status（1 は失敗で、中身はその種類）、中身の長さ、次の乱数の状態、中身

#![forbid(unsafe_code)]

mod client;

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use eiscloud::accounts;
use eiscloud::app::{App, FILE_FINISH, REGISTER, Reply, file_key, tidy};
use eiscloud::backup::{self, Failed, Home, Rules, Vault};
use eiscloud::db::{Error, Outside, Real, Result};
use eiscloud::disk::{Stopped, alone_now, read_at};
use eiscloud::files::Files;
use eiscloud::json::{Object, Raw, push_string};
use eiscloud::seal::{Key, Keys};
use eiscloud::shelf::{Folder, Shelf};
use rusqlite::types::{Value, ValueRef};

/// 試験の側が決める、時刻、乱数の状態（なければ本物の乱数）、ディスクの空き
#[derive(Clone, Default)]
struct Scripted(Arc<Mutex<(i64, Option<u32>, i64)>>);
impl Scripted {
    fn with<T>(&self, f: impl FnOnce(&mut (i64, Option<u32>, i64)) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}
impl Outside for Scripted {
    fn now(&self) -> i64 {
        self.with(|s| s.0)
    }
    /// test/harness.ts の random と同じ並び
    fn random(&self, out: &mut [u8]) {
        self.with(|(_, state, _)| {
            let Some(a) = state else { return Real.random(out) };
            for byte in out {
                *a = a.wrapping_add(0x6d2b_79f5);
                let mut t = (*a ^ (*a >> 15)).wrapping_mul(1 | *a);
                t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
                [.., *byte] = (t ^ (t >> 14)).to_le_bytes();
            }
        });
    }
    fn free(&self, _: &Path) -> i64 {
        self.with(|s| s.2)
    }
}

fn text(h: &Object<'_>, key: &str) -> Option<String> {
    Some(h.get(key)?.string()?.into_owned())
}
fn whole(h: &Object<'_>, key: &str) -> Option<i64> {
    h.get(key)?.number().map(|n| n as i64)
}

/// 行を、列の名前をキーにした JSON にする
fn sql(app: &App, h: &Object<'_>) -> Result<String> {
    let query = text(h, "sql").unwrap_or_default();
    if h.get("args").is_none() {
        app.db.raw.execute_batch(&query)?;
        return Ok("null".into());
    }
    let args = h.get("args").and_then(|a| a.array(99)).unwrap_or_default().into_iter().map(|v| {
        v.string().map_or_else(
            || v.number().map_or(Value::Null, |n| if n.fract() == 0.0 { Value::Integer(n as i64) } else { Value::Real(n) }),
            |s| Value::Text(s.into_owned()),
        )
    });
    let mut stmt = app.db.raw.prepare(&query)?;
    if stmt.column_count() == 0 {
        return Ok(stmt.execute(rusqlite::params_from_iter(args))?.to_string());
    }
    let names: Vec<String> = stmt.column_names().map(String::from).collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(args))?;
    let mut out = String::from("[");
    while let Some(row) = rows.next()? {
        out.push_str(if out.len() > 1 { ",{" } else { "{" });
        for (n, name) in names.iter().enumerate() {
            if n > 0 {
                out.push(',');
            }
            push_string(&mut out, name);
            out.push(':');
            let _ = match row.get_ref(n)? {
                ValueRef::Null => write!(out, "null"),
                ValueRef::Integer(v) => write!(out, "{v}"),
                ValueRef::Real(v) => write!(out, r#"{{"real":"{v:?}"}}"#),
                ValueRef::Blob(v) => write!(out, r#"{{"blob":"{v:?}"}}"#),
                ValueRef::Text(v) => {
                    push_string(&mut out, &String::from_utf8_lossy(v));
                    Ok(())
                }
            };
        }
        out.push('}');
    }
    Ok(out + "]")
}

/// http.rs の Server::tidy と同じ
fn clean(app: &App) -> Result<()> {
    if app.dropping()?
        && let Some(path) = app.db.raw.path().filter(|path| !path.is_empty())
        && alone_now(path)?.is_some()
    {
        app.take_over()?;
    }
    // 標準出力は試験との通り道なので、失敗のログは出さない
    let (gone, kept, _) = tidy(&app.disk, app.due()?, app.now());
    app.removed(&gone, &kept)
}
fn part(app: &App, h: &Object<'_>, body: &[u8]) -> Result<Reply> {
    let (Some(key), Some(part), Some(hash)) = (file_key(text(h, "group"), text(h, "id")), whole(h, "n"), text(h, "hash")) else {
        return Ok(Reply::bad_request());
    };
    let Some(turn) = app.disk.turn(format!("{}/{}/{part}", key.group, key.id)) else { return Ok(Reply::busy()) };
    let (n, name, offset) = match app.part_start(text(h, "authorization").as_deref(), &key, part, body.len() as i64, &hash)? {
        Ok(place) => place,
        Err(reply) => return Ok(reply),
    };
    let mut writer = turn.start(&name, offset)?;
    let _sealed = match writer.write(body).and_then(|()| writer.seal(&hash)) {
        Ok(turn) => turn,
        Err(Stopped::Taken) => return Ok(Reply::busy()),
        Err(Stopped::Differs) => return Ok(Reply::differs()),
        Err(Stopped::Disk(e)) => return Err(e.into()),
    };
    app.part_done(n, part, &hash)
}

/// 控えと戻しの途中で起こすこと。数は、フォルダの読み書きを頼んだ回数
struct Trouble<'a> {
    kit: &'a mut Kit,
    count: i64,
    /// この回数から先は、全部失敗する。to なら控えの置き場所だけ、all なら両方（強制終了と同じ）
    die: i64,
    only_to: bool,
    /// 控えの置き場所への、この回数目の書き込みで、中身を1文字変える
    flip: i64,
    writes: i64,
    /// 控えの置き場所から読むとき、この間の回数は、読めないか、違う中身が返る
    lies: Vec<Lie>,
    /// 控えの置き場所に、あと書ける量
    room: i64,
    /// この回数のときに、動いているサーバーに頼むこと
    then: Vec<(i64, String, String)>,
}
struct Lie {
    from: i64,
    to: i64,
    /// 名前がこれで終わるものだけ
    end: String,
    /// 読めない。そうでなければ、中身が1文字違う
    blind: bool,
}
struct Faulty<'a, 'b> {
    folder: Box<dyn Shelf>,
    to: bool,
    trouble: &'a RefCell<Trouble<'b>>,
}
impl Faulty<'_, '_> {
    /// 失敗させるなら Err。二つ目の値は、書く途中で止まる回か
    fn step(&self) -> std::io::Result<bool> {
        let mut t = self.trouble.borrow_mut();
        t.count += 1;
        let count = t.count;
        while let Some(n) = t.then.iter().position(|(at, ..)| *at <= count) {
            let (_, header, body) = t.then.remove(n);
            let header = Raw::parse(&header).and_then(Raw::object).expect("JSON");
            let _ = t.kit.answer(&header, body.as_bytes()).expect("途中の操作");
        }
        if t.die == count && (self.to || !t.only_to) {
            return Ok(true);
        }
        if t.die > 0 && count >= t.die && (self.to || !t.only_to) { Err(std::io::ErrorKind::NotConnected.into()) } else { Ok(false) }
    }
    fn whole(&self) -> std::io::Result<()> {
        if self.step()? { Err(std::io::ErrorKind::NotConnected.into()) } else { Ok(()) }
    }
}
impl Shelf for Faulty<'_, '_> {
    fn list(&self, dir: &str) -> std::io::Result<Vec<(String, u64)>> {
        self.whole()?;
        self.folder.list(dir)
    }
    fn size(&self, path: &str) -> std::io::Result<Option<u64>> {
        self.whole()?;
        self.folder.size(path)
    }
    fn read(&self, path: &str, at: u64, size: usize) -> std::io::Result<Vec<u8>> {
        self.whole()?;
        let mut bytes = self.folder.read(path, at, size)?;
        let t = self.trouble.borrow();
        for lie in t.lies.iter().filter(|l| self.to && (l.from..=l.to).contains(&t.count) && path.ends_with(&l.end)) {
            if lie.blind {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            if let Some(b) = bytes.last_mut() {
                *b ^= 1;
            }
        }
        Ok(bytes)
    }
    fn write(&self, path: &str, at: u64, bytes: &[u8]) -> std::io::Result<()> {
        if self.step()? {
            // 書いている途中で止まった
            self.folder.write(path, at, &bytes[..bytes.len() / 2])?;
            return Err(std::io::ErrorKind::NotConnected.into());
        }
        let mut bytes = bytes.to_vec();
        if self.to {
            let mut t = self.trouble.borrow_mut();
            t.writes += 1;
            if t.writes == t.flip
                && let Some(b) = bytes.first_mut()
            {
                *b ^= 1;
            }
            if t.room < bytes.len() as i64 {
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            t.room -= bytes.len() as i64;
        }
        self.folder.write(path, at, &bytes)
    }
    fn sync(&self, path: &str) -> std::io::Result<()> {
        self.whole()?;
        self.folder.sync(path)
    }
    fn rename(&self, from: &str, to: &str) -> std::io::Result<()> {
        self.whole()?;
        self.folder.rename(from, to)
    }
    fn remove(&self, path: &str) -> std::io::Result<()> {
        self.whole()?;
        self.folder.remove(path)
    }
    fn make_dir(&self, dir: &str) -> std::io::Result<()> {
        self.whole()?;
        self.folder.make_dir(dir)
    }
    fn remove_dir(&self, dir: &str) -> std::io::Result<()> {
        self.whole()?;
        self.folder.remove_dir(dir)
    }
    fn sync_dir(&self, dir: &str) -> std::io::Result<()> {
        self.whole()?;
        self.folder.sync_dir(dir)
    }
    fn link(&self, from: &str, to: &str) -> std::io::Result<()> {
        self.whole()?;
        self.folder.link(from, to)
    }
    fn free(&self) -> std::io::Result<Option<u64>> {
        self.whole()?;
        Ok(None)
    }
    fn in_place(&self) -> std::io::Result<bool> {
        self.whole()?;
        self.folder.in_place()
    }
}

/// 控え、戻し、続き、確認。どれもサーバーの外の仕事で、データベースの場所だけを受け取る
fn keep(kit: &mut Kit, op: &str, h: &Object<'_>) -> String {
    let outside = Scripted::default();
    outside.with(|s| *s = (whole(h, "now").unwrap_or_default(), None, i64::MAX));
    let then = h.get("then").and_then(|v| v.array(99)).unwrap_or_default().into_iter().filter_map(Raw::object);
    let then =
        then.map(|t| (whole(&t, "at").unwrap_or_default(), text(&t, "header").unwrap_or_default(), text(&t, "body").unwrap_or_default()));
    let lies = h.get("lies").and_then(|v| v.array(99)).unwrap_or_default().into_iter().filter_map(Raw::object);
    let trouble = RefCell::new(Trouble {
        kit,
        count: 0,
        die: whole(h, "die").unwrap_or_default(),
        only_to: h.get("onlyTo").is_some_and(Raw::truthy),
        flip: whole(h, "flip").unwrap_or_default(),
        writes: 0,
        lies: lies
            .map(|l| Lie {
                from: whole(&l, "from").unwrap_or_default(),
                to: whole(&l, "to").unwrap_or(i64::MAX),
                end: text(&l, "end").unwrap_or_default(),
                blind: l.get("blind").is_some_and(Raw::truthy),
            })
            .collect(),
        room: whole(h, "room").unwrap_or(i64::MAX),
        then: then.collect(),
    });
    let path = text(h, "path").unwrap_or_default();
    let db = Path::new(&path);
    let folder = |at: &Path, to: bool| -> backup::Result<Faulty<'_, '_>> {
        // 試験では、データも控えも同じフォルダの下に置くので、重なりは見ない。それは本番の実行ファイルで試す
        let folder: Box<dyn Shelf> =
            if to { Box::new(backup::open(at, &[], Arc::default())?) } else { Box::new(Folder::new(at, Arc::default())) };
        Ok(Faulty { folder, to, trouble: &trouble })
    };
    let failed = |Failed(kind, strange): &Failed| format!(r#"{{"error":"{kind}","strange":{}}}"#, backup::strange_json(strange.as_ref()));
    let at = [text(h, "files").unwrap_or_default(), text(h, "to").unwrap_or_default()];
    // 続きをするときは、控えのフォルダを使わない
    let opened = [(db.parent().unwrap_or(db), false), (Path::new(&at[0]), false), (Path::new(&at[1]), op != "finish")];
    let (dir, files, to) = match opened.map(|(at, to)| folder(at, to)) {
        [Ok(dir), Ok(files), Ok(to)] => (dir, files, to),
        [Err(e), ..] | [_, Err(e), _] | [.., Err(e)] => return format!(r#"{{"steps":0,"result":{}}}"#, failed(&e)),
    };
    let part = whole(h, "part").unwrap_or(1).unsigned_abs();
    let home = Home { db, dir: &dir, files: &files, part };
    let keys = Keys::new(&Key::parse(&text(h, "key").unwrap_or_default()).expect("鍵"));
    let to = Vault { shelf: &to, keys: &keys, part };
    let name = text(h, "name");
    let named = |name: Option<String>| name.map_or("null".into(), |name| format!("\"{name}\""));
    let count = |key, or: usize| whole(h, key).and_then(|n| usize::try_from(n).ok()).unwrap_or(or);
    let out = match op {
        "backup" => {
            let limit = whole(h, "limit").map_or(u64::MAX / 4, i64::unsigned_abs);
            let new = h.get("new").is_some_and(Raw::truthy);
            backup::backup(&home, &to, &Rules { limit, days: count("days", 7), weeks: count("weeks", 4), new }, &outside).json()
        }
        "restore" => match backup::restore(&home, &to, name.as_deref(), h.get("lacking").is_some_and(Raw::truthy), &outside) {
            Ok(r) => format!(
                r#"{{"error":null,"name":"{}","newer":{},"later":{},"files":{},"lacking":{}}}"#,
                r.name,
                r.newer,
                named(r.later),
                r.files,
                r.lacking
            ),
            Err(e) => failed(&e),
        },
        "finish" => match backup::finish(&home) {
            Ok(()) => r#"{"error":null}"#.into(),
            Err(e) => failed(&e),
        },
        "check" => match backup::check(&to, name.as_deref(), true) {
            Ok(c) => format!(
                r#"{{"error":null,"name":"{}","newer":{},"later":{},"files":{},"lacking":{},"badDb":{},"bad":{},"unread":{},"badMark":{}}}"#,
                c.name,
                c.newer,
                named(c.later),
                c.files,
                c.lacking,
                c.bad_db,
                c.bad,
                c.unread,
                c.bad_mark
            ),
            Err(e) => failed(&e),
        },
        _ => match backup::list(&to) {
            Ok(l) => {
                let names: Vec<String> = l.all.iter().map(|e| format!("\"{}\"", e.name)).collect();
                format!(r#"{{"error":null,"names":[{}],"damaged":{},"unread":{}}}"#, names.join(","), l.damaged, l.unread)
            }
            Err(e) => failed(&e),
        },
    };
    let ops = trouble.borrow().count;
    format!(r#"{{"steps":{ops},"result":{out}}}"#)
}

#[derive(Default)]
struct Kit {
    worlds: HashMap<i64, (App, Scripted)>,
    clients: client::Clients,
}
impl Kit {
    fn answer(&mut self, h: &Object<'_>, body: &[u8]) -> Result<Reply> {
        let done = |body: String| Ok(Reply::new(200, body));
        let id = whole(h, "world").unwrap_or_default();
        let op = text(h, "op").unwrap_or_default();
        if let Some(events) = self.clients.answer(&op, h, body) {
            return done(events);
        }
        let set = |outside: &Scripted| {
            let random = whole(h, "random").and_then(|n| u32::try_from(n).ok());
            outside.with(|s| *s = (whole(h, "now").unwrap_or_default(), random, whole(h, "free").unwrap_or(i64::MAX)));
        };
        // 控えの途中で、置き場所に書けるほかの人が、path を to へのリンクに替える。前のものは away によける。
        // to がなければ名前を変えるだけ、空の文字なら、空のフォルダを代わりに置く
        if op == "swap" {
            let [path, away] = ["path", "away"].map(|key| text(h, key).unwrap_or_default());
            if std::fs::rename(&path, away).is_ok() {
                match text(h, "to") {
                    Some(to) if to.is_empty() => std::fs::create_dir(path).expect("フォルダ"),
                    Some(to) => std::os::unix::fs::symlink(to, path).expect("リンク"),
                    None => {}
                }
            }
            return done("null".into());
        }
        if op == "open" {
            let outside = Scripted::default();
            set(&outside);
            let limits = [whole(h, "limit"), whole(h, "minFree")].map(Option::unwrap_or_default);
            let mut files = Files::new(text(h, "files").unwrap_or_default().into(), limits[0], limits[1]);
            files.part = whole(h, "part").unwrap_or(files.part);
            let app = App::open(&text(h, "path").unwrap_or_default(), files, Box::new(outside.clone()))?;
            clean(&app)?;
            let state = outside.clone();
            let name = format!("\"{}\"", app.room.id());
            self.worlds.insert(id, (app, state));
            return done(name);
        }
        if matches!(op.as_str(), "backup" | "restore" | "finish" | "check" | "backups") {
            return done(keep(self, &op, h));
        }
        if op == "close" {
            self.worlds.remove(&id);
            return done("null".into());
        }
        let (app, outside) = self.worlds.get_mut(&id).ok_or(Error::Version)?;
        set(outside);
        app.room.page_rows = whole(h, "pageRows").and_then(|n| usize::try_from(n).ok()).unwrap_or(app.room.page_rows);
        let person = text(h, "person");
        match op.as_str() {
            "call" => {
                // http.rs と同じく、本文を読む前に、鍵を見る
                let (path, authorization) = (text(h, "path").unwrap_or_default(), text(h, "authorization"));
                if path != REGISTER && app.caller(authorization.as_deref())?.is_none() {
                    return Ok(Reply::unauthorized());
                }
                let reply = if path == FILE_FINISH {
                    match app.finish_start(authorization.as_deref(), body)? {
                        Ok(plan) => {
                            let moved = app.disk.complete(&plan.from, &plan.to, plan.size, app.now())?;
                            app.finish_done(&plan, moved)?
                        }
                        Err(reply) => reply,
                    }
                } else {
                    app.respond(&path, authorization.as_deref(), body)?
                };
                reply.used.iter().try_for_each(|name| app.disk.touch(name, app.now()))?;
                if reply.tidy {
                    clean(app)?;
                }
                return Ok(reply);
            }
            // http.rs の receive_part と send_file を、待たずに続けてする
            "part" => return part(app, h, body),
            "get" => {
                let Some(key) = file_key(text(h, "group"), text(h, "id")) else { return Ok(Reply::not_found()) };
                let found = match app.file(text(h, "authorization").as_deref(), &key, &text(h, "hash").unwrap_or_default())? {
                    Ok(found) => found,
                    Err(reply) => return Ok(reply),
                };
                let bytes = read_at(&app.disk.read(&found.name)?, 0, found.size as usize)?;
                return done(bytes.iter().map(|b| format!("{b:02x}")).collect());
            }
            "sweep" => {
                app.sweep()?;
                clean(app)?;
            }
            "sql" => return done(sql(app, h)?),
            "addPerson" => {
                let admin = h.get("admin").is_some_and(Raw::truthy);
                let id = accounts::add_person(&app.db, outside, &text(h, "name").unwrap_or_default(), admin, text(h, "id").as_deref())?
                    .ok_or(Error::Version)?;
                return done(format!(r#"{{"id":"{id}"}}"#));
            }
            "issueCode" => {
                let code = accounts::issue_code(&app.db, outside, &person.unwrap_or_default())?;
                return done(code.map_or("null".into(), |c| format!(r#"{{"code":"{}","expiresAt":{}}}"#, c.code, c.expires_at)));
            }
            "issueRebuild" => {
                let admin = h.get("admin").is_some_and(Raw::truthy);
                let c = accounts::issue_rebuild(&app.db, outside, &text(h, "name").unwrap_or_default(), admin)?;
                return done(format!(r#"{{"code":"{}","expiresAt":{}}}"#, c.code, c.expires_at));
            }
            "cancelPerson" => return done(accounts::cancel_person(&app.db, &person.unwrap_or_default())?.to_string()),
            "removeDevice" => {
                return done(accounts::remove_device(&app.db, &text(h, "device").unwrap_or_default(), person.as_deref())?.to_string());
            }
            _ => panic!("知らない操作"),
        }
        done("null".into())
    }
}

fn main() {
    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    let mut kit = Kit::default();
    let mut lengths = [0; 8];
    // 試験の側が終わると、標準入力が閉じて、ここで終わる
    while input.read_exact(&mut lengths).is_ok() {
        let [a, b, c, d, e, f, g, h] = lengths;
        let mut header = vec![0; u32::from_le_bytes([a, b, c, d]) as usize];
        let mut body = vec![0; u32::from_le_bytes([e, f, g, h]) as usize];
        input.read_exact(&mut header).and_then(|()| input.read_exact(&mut body)).expect("途中で切れた");
        let header = String::from_utf8(header).expect("UTF-8");
        let header = Raw::parse(&header).and_then(Raw::object).expect("JSON");

        let reply = catch_unwind(AssertUnwindSafe(|| kit.answer(&header, &body)));
        let (status, body) = match reply {
            Ok(Ok(r)) => (u32::from(r.status), r.body),
            Ok(Err(e)) => (1, e.kind()),
            Err(_) => (1, "panic".into()),
        };
        // 閉じたあとは、受け取った状態をそのまま返す
        let given = whole(&header, "random").and_then(|n| u32::try_from(n).ok());
        let random =
            whole(&header, "world").and_then(|w| kit.worlds.get(&w)).map_or(kit.clients.random().or(given), |(_, s)| s.with(|s| s.1));
        let random = random.unwrap_or_default();
        let length = u32::try_from(body.len()).expect("大きすぎる");
        for n in [status, length, random] {
            output.write_all(&n.to_le_bytes()).expect("書けない");
        }
        output.write_all(body.as_bytes()).and_then(|()| output.flush()).expect("書けない");
    }
}

//! 試験用の入口。サーバーの中（時刻、ID の乱数、データベース）を、試験の側から直接さわる。
//! 本番用の実行ファイル（eiscloud）とは別の実行ファイルなので、本番には入らない。
//!
//! 標準入力で1つ受けるたびに、標準出力に1つ返す。どちらも、長さ2つ（リトルエンディアンの u32）のあとに中身が続く。
//! - 受ける形: 見出しの長さ、本文の長さ、見出し（JSON）、本文
//! - 返す形: status（1 は失敗で、中身はその種類）、中身の長さ、次の乱数の状態、中身

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use eiscloud::accounts;
use eiscloud::app::{App, FILE_FINISH, REGISTER, Reply, file_key, tidy};
use eiscloud::db::{Error, Outside, Real, Result};
use eiscloud::disk::{Stopped, read_at};
use eiscloud::files::Files;
use eiscloud::json::{Object, Raw, push_string};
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

fn clean(app: &App) -> Result<()> {
    let (gone, kept) = tidy(&app.disk, app.due()?, app.now());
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

#[derive(Default)]
struct Kit {
    worlds: HashMap<i64, (App, Scripted)>,
}
impl Kit {
    fn answer(&mut self, h: &Object<'_>, body: &[u8]) -> Result<Reply> {
        let done = |body: String| Ok(Reply::new(200, body));
        let id = whole(h, "world").unwrap_or_default();
        let op = text(h, "op").unwrap_or_default();
        let set = |outside: &Scripted| {
            let random = whole(h, "random").and_then(|n| u32::try_from(n).ok());
            outside.with(|s| *s = (whole(h, "now").unwrap_or_default(), random, whole(h, "free").unwrap_or(i64::MAX)));
        };
        if op == "open" {
            let outside = Scripted::default();
            set(&outside);
            let limits = [whole(h, "limit"), whole(h, "minFree")].map(Option::unwrap_or_default);
            let mut files = Files::new(text(h, "files").unwrap_or_default().into(), limits[0], limits[1]);
            files.part = whole(h, "part").unwrap_or(files.part);
            let app = App::open(&text(h, "path").unwrap_or_default(), files, Box::new(outside.clone()))?;
            clean(&app)?;
            let state = outside.clone();
            self.worlds.insert(id, (app, state));
            return done("null".into());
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
                let id = accounts::add_person(&app.db, outside, &text(h, "name").unwrap_or_default(), admin, None)?;
                return done(format!(r#"{{"id":"{id}"}}"#));
            }
            "issueCode" => {
                let code = accounts::issue_code(&app.db, outside, &person.unwrap_or_default())?;
                return done(code.map_or("null".into(), |c| format!(r#"{{"code":"{}","expiresAt":{}}}"#, c.code, c.expires_at)));
            }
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
        let random = whole(&header, "world").and_then(|w| kit.worlds.get(&w)).map_or(given, |(_, s)| s.with(|s| s.1)).unwrap_or_default();
        let length = u32::try_from(body.len()).expect("大きすぎる");
        for n in [status, length, random] {
            output.write_all(&n.to_le_bytes()).expect("書けない");
        }
        output.write_all(body.as_bytes()).and_then(|()| output.flush()).expect("書けない");
    }
}

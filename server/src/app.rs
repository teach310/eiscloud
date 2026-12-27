//! HTTP を知らない、窓口の本体

use std::fmt::Write;

use crate::accounts::{self, Caller, Desk, Registered};
use crate::db::{Db, Outside, Result};
use crate::json::{Object, Raw, is_js_space, length, push_string};
use crate::protocol::{NAME_CHARS, OPS_PER_REQUEST, is_group_id, is_item_id, is_person_id};
use crate::room::{self, Op, Room};

pub struct Reply {
    pub status: u16,
    pub body: String,
}
impl Reply {
    fn ok(body: String) -> Reply {
        Reply { status: 200, body }
    }
    fn error(status: u16, code: &str) -> Reply {
        Reply { status, body: format!(r#"{{"error":"{code}"}}"#) }
    }
    /// 登録のない相手には、道があるかどうかも含めて、いつもこれだけを返す
    pub fn unauthorized() -> Reply {
        Reply::error(401, "unauthorized")
    }
    pub fn not_found() -> Reply {
        Reply::error(404, "not_found")
    }
    pub fn too_large() -> Reply {
        Reply::error(413, "too_large")
    }
    pub fn internal() -> Reply {
        Reply::error(500, "internal")
    }
    fn bad_request() -> Reply {
        Reply::error(400, "bad_request")
    }
    fn forbidden() -> Reply {
        Reply::error(403, "forbidden")
    }
}

pub const REGISTER: &str = "/v1/register";
/// ログに書いてよい道の名前。知らない道は書かない（URL に何が入っているか分からないため）
pub const ROUTES: [&str; 10] = [
    REGISTER,
    "/v1/sync",
    "/v1/recover",
    "/v1/history",
    "/v1/trash",
    "/v1/me",
    "/v1/devices",
    "/v1/devices/remove",
    "/v1/people/add",
    "/v1/codes",
];

/// 文字列を JSON に入れる形にする
fn quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    push_string(&mut out, s);
    out
}
fn join<T>(list: &[T], write: impl Fn(&T, &mut String)) -> String {
    let mut out = String::new();
    for (n, v) in list.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        write(v, &mut out);
    }
    out
}

fn is_name(s: &str) -> bool {
    !s.chars().all(is_js_space) && length(s) <= NAME_CHARS
}
/// 欠けているものは null と同じに扱う
fn or_null<'a>(v: Option<Raw<'a>>) -> Option<Raw<'a>> {
    v.filter(|v| !v.is_null())
}
/// 続きの印。整数でなければ Err
fn cursor(v: Option<Raw<'_>>) -> std::result::Result<Option<i64>, ()> {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let Some(v) = or_null(v) else { return Ok(None) };
    let n = v.number().filter(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE).ok_or(())?;
    Ok(Some(n as i64))
}
fn id(v: Option<Raw<'_>>, ok: fn(&str) -> bool) -> Option<String> {
    v?.string().filter(|s| ok(s)).map(|s| s.into_owned())
}
/// 目印（uid）が壊れた変更は、結果を返す先が分からないので、全体を断る。ほかのおかしさは1件ごとに invalid で返す
fn ops<'a>(v: Option<Raw<'a>>) -> Option<Vec<Op<'a>>> {
    objects(v)?.into_iter().map(|body| Some(Op { uid: id(body.get("uid"), is_item_id)?, body })).collect()
}
fn objects<'a>(v: Option<Raw<'a>>) -> Option<Vec<Object<'a>>> {
    v?.array(OPS_PER_REQUEST)?.into_iter().map(Raw::object).collect()
}

pub struct App {
    pub db: Db,
    outside: Box<dyn Outside>,
    desk: Desk,
    pub room: Room,
}

impl App {
    pub fn open(path: &str, outside: Box<dyn Outside>) -> Result<App> {
        let db = Db::open(path)?;
        let room = Room::open(&db, &*outside)?;
        Ok(App { db, outside, desk: Desk::default(), room })
    }
    pub fn outside(&self) -> &dyn Outside {
        &*self.outside
    }

    /// Authorization ヘッダーの鍵だけで決める。Tailscale などが付ける名乗りのヘッダーは見ない
    pub fn caller(&self, authorization: Option<&str>) -> Result<Option<Caller>> {
        let key = authorization
            .and_then(|v| v.strip_prefix("Bearer "))
            .filter(|k| k.len() == 43 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
        key.map_or(Ok(None), |key| accounts::authenticate(&self.db, key))
    }

    /// 本文を読み切ったあとの、リクエスト1つ。登録だけは鍵がなくてよい
    pub fn respond(&mut self, route: &str, authorization: Option<&str>, body: &[u8]) -> Result<Reply> {
        // 正しくない UTF-8 は U+FFFD にして読む
        let text = String::from_utf8_lossy(body);
        if route == REGISTER {
            return self.register(Raw::parse(&text));
        }
        let Some(body) = Raw::parse(&text) else { return Ok(Reply::bad_request()) };
        // 本文を待つ間に端末が外されたかもしれないので、もう一度見る
        match self.caller(authorization)? {
            Some(me) => self.handle(route, me, body),
            None => Ok(Reply::unauthorized()),
        }
    }

    fn register(&mut self, body: Option<Raw<'_>>) -> Result<Reply> {
        let read = || {
            let b = body?.object()?;
            let code = b.get("code")?.string().filter(|c| length(c) <= 32)?.into_owned();
            Some((code, id(b.get("name"), is_name)?))
        };
        let Some((code, name)) = read() else { return Ok(Reply::unauthorized()) };
        Ok(match self.desk.register(&self.db, &*self.outside, &code, &name)? {
            Registered::Done { key, device, person } => Reply::ok(format!(r#"{{"key":"{key}","device":"{device}","person":"{person}"}}"#)),
            Registered::BadCode => Reply::unauthorized(),
            Registered::Throttled => Reply::error(429, "try_later"),
        })
    }

    fn handle(&self, route: &str, mut me: Caller, body: Raw<'_>) -> Result<Reply> {
        let App { db, outside, .. } = self;
        let Some(b) = body.object() else { return Ok(Reply::bad_request()) };
        if let Some(tab) = or_null(b.get("tab")) {
            let Some(tab) = id(Some(tab), is_item_id) else { return Ok(Reply::bad_request()) };
            me.screen = format!("{}/{tab}", me.device);
        }
        let own = if me.admin { None } else { Some(me.person.as_str()) };
        let body = match route {
            "/v1/sync" => {
                let read = || {
                    let token = b.get("token")?;
                    let token = if token.is_null() { None } else { Some(token.string()?) };
                    Some((token, b.get("now")?.number().filter(|n| n.is_finite())?, ops(b.get("ops"))?))
                };
                match read() {
                    Some((token, now, ops)) => self.room.sync(db, outside.now(), &me, token.as_deref(), now, &ops)?,
                    None => None,
                }
            }
            "/v1/recover" => {
                let read = || Some((b.get("token")?.string()?, objects(b.get("groups"))?, objects(b.get("items"))?));
                match read() {
                    Some((token, groups, items)) => match self.room.recover(db, outside.now(), &me, &token, &groups, &items)? {
                        None => return Ok(Reply::error(409, "not_rewound")),
                        done => done,
                    },
                    None => None,
                }
            }
            "/v1/history" => match (id(b.get("group"), is_group_id), id(b.get("id"), is_item_id), cursor(b.get("before"))) {
                (Some(group), Some(id), Ok(before)) => Some(room::history(db, outside.now(), &me, (&group, &id), before)?),
                _ => None,
            },
            "/v1/trash" => match cursor(b.get("before")) {
                Ok(before) => Some(room::trash(db, outside.now(), &me, before)?),
                Err(()) => None,
            },
            "/v1/me" => {
                let people = join(&accounts::people(db)?, |p, out| {
                    let _ = write!(out, r#"{{"id":"{}","name":{}}}"#, p.id, quoted(&p.name));
                });
                let Caller { person, device, admin, .. } = &me;
                Some(format!(r#"{{"person":"{person}","device":"{device}","admin":{admin},"people":[{people}]}}"#))
            }
            "/v1/devices" => {
                let devices = join(&accounts::devices(db, own)?, |d, out| {
                    let accounts::Device { id, person, name, created_at } = d;
                    let _ = write!(out, r#"{{"id":"{id}","person":"{person}","name":{},"createdAt":{created_at}}}"#, quoted(name));
                });
                Some(format!(r#"{{"devices":[{devices}]}}"#))
            }
            "/v1/devices/remove" => match id(b.get("device"), is_person_id) {
                Some(device) if !accounts::remove_device(db, &device, own)? => return Ok(Reply::not_found()),
                Some(_) => Some("{}".into()),
                None => None,
            },
            "/v1/people/add" | "/v1/codes" if !me.admin => return Ok(Reply::forbidden()),
            "/v1/people/add" => match b.get("name").and_then(|v| Some((id(Some(v), is_name)?, v.rewrite(0)?))) {
                Some((name, shown)) => {
                    let id = accounts::add_person(db, &**outside, &name, false, None)?;
                    Some(format!(r#"{{"id":"{id}","name":{shown}}}"#))
                }
                None => None,
            },
            "/v1/codes" => match id(b.get("person"), is_person_id) {
                Some(person) => match accounts::issue_code(db, &**outside, &person)? {
                    Some(c) => Some(format!(r#"{{"code":"{}","person":"{person}","expiresAt":{}}}"#, c.code, c.expires_at)),
                    None => return Ok(Reply::not_found()),
                },
                None => None,
            },
            _ => return Ok(Reply::not_found()),
        };
        Ok(body.map_or_else(Reply::bad_request, Reply::ok))
    }

    pub fn sweep(&self) -> Result<()> {
        room::sweep(&self.db, self.outside.now())
    }
}

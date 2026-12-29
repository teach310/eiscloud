//! HTTP を知らない、窓口の本体

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Arc;

use crate::accounts::{self, Caller, Claim, Desk, Registered};
use crate::db::{Db, Error, Outside, Result};
use crate::disk::Disk;
use crate::files::{self, Begin, Files, Finish, Found, Key, Plan, Start, Waiting, waiting};
use crate::json::{Object, Raw, is_js_space, length, push_string};
use crate::protocol::{
    KEEP_MS, MAX_SAFE, NAME_CHARS, OPS_PER_REQUEST, SERVERS, is_file_id, is_group_id, is_hash, is_item_id, is_person_id, is_secret,
};
use crate::room::{self, Op, Room};

#[derive(Default)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    /// 返事の前に、「最後に使われた時」をディスクに残す、ファイルの名前
    pub used: Vec<String>,
    /// すぐ消してよいファイルができた
    pub tidy: bool,
}
impl Reply {
    pub fn new(status: u16, body: String) -> Reply {
        Reply { status, body, ..Reply::default() }
    }
    fn ok(body: String) -> Reply {
        Reply::new(200, body)
    }
    pub fn error(status: u16, code: &str) -> Reply {
        Reply::new(status, format!(r#"{{"error":"{code}"}}"#))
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
    pub fn bad_request() -> Reply {
        Reply::error(400, "bad_request")
    }
    fn forbidden() -> Reply {
        Reply::error(403, "forbidden")
    }
    /// 置く場所がない。あとで空くことがある
    pub fn full() -> Reply {
        Reply::error(507, "full")
    }
    /// 同じものを、ほかの接続が書いている。少し待って、もう一度
    pub fn busy() -> Reply {
        Reply::error(409, "busy")
    }
    /// 前に届いたものや、端末の言うものと、中身が違う
    pub fn differs() -> Reply {
        Reply::error(422, "differs")
    }
}

pub const REGISTER: &str = "/v1/register";
pub const FILE_PART: &str = "/v1/files/part";
pub const FILE_FINISH: &str = "/v1/files/finish";
pub const FILE_GET: &str = "/v1/files/get";
/// ログに書いてよい道の名前。知らない道は書かない（URL に何が入っているか分からないため）
pub const ROUTES: [&str; 16] = [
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
    "/v1/files/begin",
    FILE_PART,
    FILE_FINISH,
    "/v1/files/cancel",
    FILE_GET,
    "/v1/files/usage",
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
    let Some(v) = or_null(v) else { return Ok(None) };
    let n = v.number().filter(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE as f64).ok_or(())?;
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

/// ファイルを指す、まとまりと ID
pub fn file_key(group: Option<String>, id: Option<String>) -> Option<Key> {
    Some(Key { group: group.filter(|g| is_group_id(g))?, id: id.filter(|i| is_file_id(i))? })
}

/// Authorization ヘッダーの鍵だけで決める。Tailscale などが付ける名乗りのヘッダーは見ない
pub fn caller(db: &Db, authorization: Option<&str>) -> Result<Option<Caller>> {
    let key = authorization
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|k| k.len() == 43 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
    key.map_or(Ok(None), |key| accounts::authenticate(db, key))
}

pub struct App {
    pub db: Db,
    outside: Box<dyn Outside>,
    desk: Desk,
    pub room: Room,
    pub files: Files,
    pub disk: Arc<Disk>,
}
/// ディスクの読み書きをはさんで、続きがあるか、もう返事が決まったか
pub type Next<T> = std::result::Result<T, Reply>;

impl App {
    pub fn open(path: &str, files: Files, outside: Box<dyn Outside>) -> Result<App> {
        let db = Db::open(path)?;
        let disk = Arc::new(Disk::open(&files.dir)?);
        let desk = files::Desk { files: &files, db: &db, outside: &*outside };
        let room = Room::open(&desk)?;
        desk.reconcile(&disk.list()?)?;
        room::sweep(&desk)?;
        Ok(App { db, outside, desk: Desk::default(), room, files, disk })
    }
    fn file_desk(&self) -> files::Desk<'_> {
        files::Desk { files: &self.files, db: &self.db, outside: &*self.outside }
    }
    pub fn now(&self) -> i64 {
        self.outside.now()
    }
    pub fn outside(&self) -> &dyn Outside {
        &*self.outside
    }

    pub fn caller(&self, authorization: Option<&str>) -> Result<Option<Caller>> {
        caller(&self.db, authorization)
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
            let claim = Claim {
                person: id(b.get("person"), is_person_id),
                secret: id(b.get("secret"), is_secret),
                servers: b
                    .get("servers")
                    .and_then(|v| v.array(SERVERS))
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|v| id(Some(v), is_item_id))
                    .collect(),
            };
            Some((code, id(b.get("name"), is_name)?, claim))
        };
        let Some((code, name, claim)) = read() else { return Ok(Reply::unauthorized()) };
        Ok(match self.desk.register(&self.db, &*self.outside, self.room.id(), &code, &name, &claim)? {
            Registered::Done { key, device, person, secret } => {
                let server = self.room.id();
                Reply::ok(format!(r#"{{"key":"{key}","device":"{device}","person":"{person}","secret":"{secret}","server":"{server}"}}"#))
            }
            Registered::BadCode => Reply::unauthorized(),
            Registered::Refused(why) => Reply::error(409, why),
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
        let finish = |done: room::Done| {
            let used = done.used;
            done.body.map_or_else(Reply::bad_request, |body| Reply { used, ..Reply::ok(body) })
        };
        let key = || file_key(id(b.get("group"), is_group_id), id(b.get("id"), is_file_id));
        let own = if me.admin { None } else { Some(me.person.as_str()) };
        let body = match route {
            "/v1/sync" => {
                let read = || {
                    let token = b.get("token")?;
                    let token = if token.is_null() { None } else { Some(token.string()?) };
                    Some((token, b.get("now")?.number().filter(|n| n.is_finite())?, ops(b.get("ops"))?))
                };
                match read() {
                    Some((token, now, ops)) => return Ok(finish(self.room.sync(self.file_desk(), &me, token.as_deref(), now, &ops)?)),
                    None => None,
                }
            }
            "/v1/recover" => {
                let read = || Some((b.get("token")?.string()?, objects(b.get("groups"))?, objects(b.get("items"))?));
                match read() {
                    Some((token, groups, items)) => match self.room.recover(self.file_desk(), &me, &token, &groups, &items)? {
                        room::Done { body: None, .. } => return Ok(Reply::error(409, "not_rewound")),
                        done => return Ok(Reply { tidy: self.file_desk().has_due()?, ..finish(done) }),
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
                let mut people = accounts::people(db)?;
                people.retain(|p| !p.waiting);
                let people = join(&people, |p, out| {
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
                    let id = accounts::add_person(db, &**outside, &name, false, None)?.ok_or(Error::Version)?;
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
            "/v1/files/begin" => return self.begin(&me, &b),
            "/v1/files/cancel" => match key() {
                Some(key) => {
                    db.tx(|| self.file_desk().cancel(&me, &key))?;
                    return Ok(Reply { tidy: true, ..Reply::ok("{}".into()) });
                }
                None => None,
            },
            "/v1/files/usage" => Some(format!(r#"{{"used":{},"limit":{}}}"#, self.file_desk().used()?, self.files.limit)),
            _ => return Ok(Reply::not_found()),
        };
        Ok(body.map_or_else(Reply::bad_request, Reply::ok))
    }

    // ---- ファイル。ディスクの読み書きは、呼ぶ側がこれらの間にはさむ ----

    fn begin(&self, me: &Caller, b: &Object<'_>) -> Result<Reply> {
        let read = || {
            let size = b.get("size")?.number().filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= MAX_SAFE as f64)? as i64;
            let hash = match or_null(b.get("hash")) {
                Some(hash) => Some(id(Some(hash), is_hash)?),
                None => None,
            };
            let lost = match or_null(b.get("lost")) {
                Some(token) => Some(token.string()?),
                None => None,
            };
            let ask = b.get("ask").is_some_and(|v| v.is_bool() && v.truthy());
            Some((file_key(id(b.get("group"), is_group_id), id(b.get("id"), is_file_id))?, size, hash, lost, ask))
        };
        let Some((key, size, hash, lost, ask)) = read() else { return Ok(Reply::bad_request()) };
        let lost = lost.map_or(Ok(false), |t| self.room.is_lost(self.file_desk(), me, &t))?;
        Ok(match self.db.tx(|| self.file_desk().begin(me, &key, size, hash.as_deref(), lost, ask))? {
            Begin::Done => Reply { tidy: self.file_desk().has_due()?, ..Reply::ok(r#"{"done":true,"have":[]}"#.into()) },
            Begin::Send { have } => {
                let have = join(&have, |(from, to), out| {
                    let _ = write!(out, "[{from},{to}]");
                });
                Reply::ok(format!(r#"{{"done":false,"have":[{have}]}}"#))
            }
            Begin::Unwanted => Reply::ok(r#"{"done":false,"have":[],"wanted":false}"#.into()),
            Begin::NotFound => Reply::not_found(),
            Begin::Differs => Reply::differs(),
            Begin::Full => Reply::full(),
        })
    }
    /// 1つの部分を書く場所
    pub fn part_start(&self, authorization: Option<&str>, key: &Key, part: i64, len: i64, hash: &str) -> Result<Next<(i64, String, i64)>> {
        let Some(me) = self.caller(authorization)? else { return Ok(Err(Reply::unauthorized())) };
        Ok(match self.file_desk().start(&me, key, part, len, hash)? {
            Start::Write { n, name, offset } => Ok((n, name, offset)),
            Start::Have => Err(Reply::ok("{}".into())),
            Start::NotFound => Err(Reply::not_found()),
            Start::Differs => Err(Reply::differs()),
            Start::Full => Err(Reply::full()),
        })
    }
    pub fn part_done(&self, n: i64, part: i64, hash: &str) -> Result<Reply> {
        let kept = self.db.tx(|| self.file_desk().wrote(n, part, hash))?;
        Ok(if kept { Reply::ok("{}".into()) } else { Reply::not_found() })
    }
    pub fn finish_start(&self, authorization: Option<&str>, body: &[u8]) -> Result<Next<Plan>> {
        let Some(me) = self.caller(authorization)? else { return Ok(Err(Reply::unauthorized())) };
        let text = String::from_utf8_lossy(body);
        let read = || {
            let b = Raw::parse(&text)?.object()?;
            Some((file_key(id(b.get("group"), is_group_id), id(b.get("id"), is_file_id))?, id(b.get("hash"), is_hash)?))
        };
        let Some((key, hash)) = read() else { return Ok(Err(Reply::bad_request())) };
        Ok(match self.db.tx(|| self.file_desk().finish(&me, &key, &hash))? {
            Finish::Move(plan) => Ok(plan),
            Finish::Done => Err(Reply { tidy: self.file_desk().has_due()?, ..Reply::ok("{}".into()) }),
            Finish::NotFound => Err(Reply::not_found()),
            Finish::Incomplete => Err(Reply::error(409, "incomplete")),
            Finish::Differs => Err(Reply::differs()),
            // 片づけが済めば、次に終わらせに来たときに受け取れる
            Finish::Busy => Err(Reply { tidy: true, ..Reply::busy() }),
        })
    }
    /// moved は、ディスクの上で、確認し終えたものになったか
    pub fn finish_done(&self, plan: &Plan, moved: bool) -> Result<Reply> {
        if !moved {
            return Ok(Reply::error(409, "incomplete"));
        }
        let kept = self.db.tx(|| self.file_desk().finished(plan))?;
        Ok(if kept { Reply::ok("{}".into()) } else { Reply::not_found() })
    }
    /// 受け取ってよいファイル。見えない、ない、まだ届いていない、のどれでも同じ返事にする
    pub fn file(&self, authorization: Option<&str>, key: &Key, hash: &str) -> Result<Next<Found>> {
        let Some(me) = self.caller(authorization)? else { return Ok(Err(Reply::unauthorized())) };
        Ok(self.file_desk().read(&me, key, hash)?.ok_or_else(Reply::not_found))
    }

    // ---- 片づけ ----

    pub fn sweep(&self) -> Result<()> {
        room::sweep(&self.file_desk())
    }
    pub fn dropping(&self) -> Result<bool> {
        self.file_desk().dropping()
    }
    pub fn take_over(&self) -> Result<()> {
        self.file_desk().take_over()
    }
    /// いますぐディスクから消すもの
    pub fn due(&self) -> Result<Vec<(bool, String)>> {
        self.file_desk().due()
    }
    pub fn waiting(&self) -> Result<Waiting> {
        waiting(&self.db, self.now())
    }
    /// 預かっている量と、上限
    pub fn used(&self) -> Result<(i64, i64)> {
        Ok((self.file_desk().used()?, self.files.limit))
    }
    pub fn removed(&self, names: &[String], kept: &[(String, i64)]) -> Result<()> {
        self.file_desk().removed(names, kept)
    }
}

/// 消してよいと言われたものを、ディスクから消す。返すのは、消したものと、最近使われていたので残したもの。
/// 消せなかったものは、次の片づけでもう一度消す。3つ目は、その失敗の種類ごとの数
pub fn tidy(disk: &Disk, due: Vec<(bool, String)>, now: i64) -> (Vec<String>, Vec<(String, i64)>, Failures) {
    let (mut gone, mut kept, mut failed) = (Vec::new(), Vec::new(), Failures::new());
    for (whole, name) in due {
        match disk.expire(whole, &name, now - KEEP_MS) {
            Ok(None) => gone.push(name),
            Ok(Some(used)) => kept.push((name, used)),
            Err(e) => *failed.entry(Error::from(e).kind()).or_default() += 1,
        }
    }
    (gone, kept, failed)
}
/// 失敗の種類と、その数
pub type Failures = BTreeMap<String, usize>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 片づけられなかったものは_種類ごとに数える() {
        let dir = std::env::temp_dir().join(format!("eiscloud-tidy-{}", std::process::id()));
        let disk = Disk::open(&dir).unwrap();
        let [a, b, gone] = ["a", "b", "c"].map(|c| c.repeat(32));
        // 自分を指すリンクは、最後に使われた時を調べられない
        for name in [&a, &b] {
            let path = dir.join("whole").join(name);
            std::os::unix::fs::symlink(&path, &path).unwrap();
        }
        let (done, kept, failed) = tidy(&disk, [a, b, gone.clone()].map(|name| (true, name)).into(), 0);
        assert_eq!((done, kept), (vec![gone], vec![]));
        assert_eq!(failed.values().copied().collect::<Vec<_>>(), [2]);
        assert!(failed.keys().all(|kind| kind.starts_with("disk:")));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

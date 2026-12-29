//! 端末の同期の部品（eiscloud-client）を、試験の側から動かす。
//!
//! 通信は、ここではしない。要る所まで進んだら「これを送りたい」と返して止まり、試験の側から返事をもらって続ける。
//! 切断、遅れ、割り込みは、全部、試験の側（test/harness.ts）が起こす。

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::future::poll_fn;
use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use eiscloud::db::Outside as _;
use eiscloud::json::{Object, Raw, push_string};
use eiscloud_client::outside::{Incoming, Later, Net, Offline, Outside, PartInfo, Received, Reply, Wanted};
use eiscloud_client::protocol::Scope;
use eiscloud_client::store::Store;
use eiscloud_client::{
    Added, Body, Changed, Cloud, Error, FileRef, FileState, FileView, Forgot, GroupView, Held, ItemView, NewFile, Options, Outcome,
    PlaceError, Presence, Progress, Result, Unknown, Version,
};

use crate::{Scripted, text, whole};

/// 試験の側に伝えること。JSON の配列の中身
type Events = Rc<RefCell<Vec<String>>>;

/// 試験の側が決める時刻と、サーバーと同じ1本の乱数。待つのは、試験の側に頼む
#[derive(Clone)]
struct Script {
    clock: Scripted,
    /// 先に決めてある ID。乱数より先に使う
    ids: Rc<RefCell<VecDeque<Vec<u8>>>>,
    wire: Wire,
    /// 読み書きが1つ終わるたびに、試験の側を待つ
    paused: Rc<Cell<bool>>,
}
impl Outside for Script {
    fn now(&self) -> i64 {
        self.clock.now()
    }
    fn random(&self, out: &mut [u8]) {
        match self.ids.borrow_mut().pop_front() {
            Some(id) => out.copy_from_slice(&id),
            None => self.clock.random(out),
        }
    }
    fn sleep(&self, ms: u64) -> Later<'_, ()> {
        let wait = self.wire.ask("sleep", &format!(r#""ms":{ms}"#));
        Box::pin(async move { drop(wait.await) })
    }
    fn offload(&self, work: Box<dyn FnOnce() + Send>) -> Later<'_, ()> {
        // 順番が毎回同じになるように、ここでする
        work();
        let wait = self.paused.get().then(|| self.wire.ask("offload", r#""work":true"#));
        Box::pin(async move {
            if let Some(wait) = wait {
                drop(wait.await);
            }
        })
    }
}

/// 返事を待っている通信
struct Call {
    answer: Option<std::result::Result<Answer, Offline>>,
    waker: Option<Waker>,
    sent: Option<Rc<Cell<u64>>>,
}
struct Answer {
    status: Option<u16>,
    body: String,
    server: Option<String>,
}
type Calls = Rc<RefCell<HashMap<i64, Call>>>;
#[derive(Clone)]
struct Wire {
    /// どの端末の通信か
    cloud: i64,
    next: Rc<Cell<i64>>,
    calls: Calls,
    events: Events,
}
/// やめたら、待っていたことも忘れ、試験の側にも伝える
struct Waiting {
    id: i64,
    calls: Calls,
    events: Events,
}
impl Future for Waiting {
    type Output = std::result::Result<Answer, Offline>;
    fn poll(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut calls = self.calls.borrow_mut();
        let Some(call) = calls.get_mut(&self.id) else { return Poll::Ready(Err(Offline)) };
        if let Some(answer) = call.answer.take() {
            calls.remove(&self.id);
            return Poll::Ready(answer);
        }
        call.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}
impl Drop for Waiting {
    fn drop(&mut self) {
        if self.calls.borrow_mut().remove(&self.id).is_some() {
            self.events.borrow_mut().push(format!(r#"{{"t":"stop","call":{}}}"#, self.id));
        }
    }
}
impl Wire {
    fn ask(&self, t: &str, rest: &str) -> Waiting {
        let id = self.next.get();
        self.next.set(id + 1);
        self.calls.borrow_mut().insert(id, Call { answer: None, waker: None, sent: None });
        self.events.borrow_mut().push(format!(r#"{{"t":"{t}","cloud":{},"call":{id},{rest}}}"#, self.cloud));
        Waiting { id, calls: self.calls.clone(), events: self.events.clone() }
    }
}
fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}
fn from_hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("16進")).collect()
}
fn read_all(mut body: Body) -> String {
    let mut bytes = Vec::new();
    body.read_to_end(&mut bytes).expect("読む");
    to_hex(&bytes)
}
/// 試験の側にある、受け取っている途中の中身
struct Stream {
    wire: Wire,
    id: i64,
}
impl Incoming for Stream {
    fn next(&mut self) -> Later<'_, std::result::Result<Option<Vec<u8>>, Offline>> {
        let wait = self.wire.ask("next", &format!(r#""stream":{}"#, self.id));
        Box::pin(async move {
            let got = wait.await?;
            Ok((got.status == Some(200)).then(|| from_hex(&got.body)))
        })
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.wire.events.borrow_mut().push(format!(r#"{{"t":"close","stream":{}}}"#, self.id));
    }
}
impl Net for Wire {
    fn call<'a>(&'a self, path: &'a str, key: Option<&'a str>, body: String) -> Later<'a, std::result::Result<Reply, Offline>> {
        let key = key.map_or("null".into(), string);
        let wait = self.ask("call", &format!(r#""path":"{path}","key":{key},"body":{body}"#));
        Box::pin(async move { wait.await.map(reply) })
    }
    fn send<'a>(
        &'a self,
        key: &'a str,
        part: PartInfo<'a>,
        body: Body,
        sent: &'a dyn Fn(u64),
    ) -> Later<'a, std::result::Result<Reply, Offline>> {
        let [key, group, id, hash] = [key, part.group, part.id, part.hash].map(string);
        let mut wait = self.ask(
            "part",
            &format!(r#""key":{key},"group":{group},"id":{id},"part":{},"hash":{hash},"hex":"{}""#, part.part, read_all(body)),
        );
        let now = Rc::new(Cell::new(0));
        if let Some(call) = self.calls.borrow_mut().get_mut(&wait.id) {
            call.sent = Some(now.clone());
        }
        let mut last = 0;
        Box::pin(poll_fn(move |cx| {
            if now.get() > last {
                last = now.get();
                sent(last);
            }
            std::pin::Pin::new(&mut wait).poll(cx).map(|got| got.map(reply))
        }))
    }
    fn receive<'a>(&'a self, key: &'a str, file: Wanted<'a>, from: u64) -> Later<'a, std::result::Result<Received, Offline>> {
        let [key, group, id, hash] = [key, file.group, file.id, file.hash].map(string);
        let wait = self.ask("get", &format!(r#""key":{key},"group":{group},"id":{id},"hash":{hash},"from":{from}"#));
        let id = wait.id;
        Box::pin(async move {
            let got = wait.await?;
            let stream = (got.body == "stream").then(|| Box::new(Stream { wire: self.clone(), id }) as Box<dyn Incoming>);
            Ok(Received { status: got.status.unwrap_or(500), body: stream })
        })
    }
}
fn reply(a: Answer) -> Reply {
    Reply { status: a.status.unwrap_or(500), body: a.body, server: a.server }
}

struct Awake(AtomicBool);
impl Wake for Awake {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}
struct Task {
    cloud: i64,
    work: Later<'static, Result<String>>,
    awake: Arc<Awake>,
}
struct Client {
    cloud: Rc<Cloud>,
    store: Rc<Store>,
    script: Script,
}

#[derive(Default)]
pub struct Clients {
    stores: HashMap<i64, Rc<Store>>,
    clouds: HashMap<i64, Client>,
    tasks: BTreeMap<i64, Task>,
    next: Rc<Cell<i64>>,
    calls: Calls,
    events: Events,
    /// 最後に使った乱数の状態
    random: Option<u32>,
}

impl Clients {
    pub fn random(&self) -> Option<u32> {
        self.random
    }
    /// 端末の操作なら、試験の側に返すこと
    pub fn answer(&mut self, op: &str, h: &Object<'_>, body: &[u8]) -> Option<String> {
        self.random = None;
        let op = op.strip_prefix("client:")?;
        let body = std::str::from_utf8(body).expect("UTF-8");
        let id = whole(h, "id").unwrap_or_default();
        match op {
            "store" => {
                let store = match text(h, "dir") {
                    Some(dir) => Store::open(Path::new(&dir)),
                    None => Store::in_memory(PathBuf::from(text(h, "bodies").unwrap_or_default())),
                };
                match store {
                    Ok(store) => drop(self.stores.insert(id, Rc::new(store))),
                    Err(e) => return Some(format!(r#"{{"error":"{e}"}}"#)),
                }
                Some("{}".into())
            }
            "closeStore" => {
                self.stores.remove(&id);
                Some("{}".into())
            }
            "table" => Some(dump(&self.stores[&id], &text(h, "table").unwrap_or_default())),
            "load" => {
                load(&self.stores[&id], body);
                Some("{}".into())
            }
            "sql" => {
                let done = self.stores[&id].raw.execute_batch(body);
                Some(format!("{{\"ok\":{}}}", done.is_ok()))
            }
            "open" => {
                let wire = Wire { cloud: id, next: self.next.clone(), calls: self.calls.clone(), events: self.events.clone() };
                let script = Script { clock: Scripted::default(), ids: Rc::default(), wire: wire.clone(), paused: Rc::default() };
                script.clock.with(|s| s.0 = whole(h, "now").unwrap_or_default());
                let options = Options {
                    merge_ms: whole(h, "mergeMs").unwrap_or_default(),
                    keep_bytes: whole(h, "keepBytes").map(i64::unsigned_abs),
                    part_bytes: whole(h, "partBytes").unwrap_or(1).unsigned_abs(),
                    keep_files: text(h, "keepFiles").as_deref() != Some("false"),
                };
                let store = self.stores[&whole(h, "store").unwrap_or_default()].clone();
                let mut opening = std::pin::pin!(Cloud::open(store.clone(), Rc::new(wire), Rc::new(script.clone()), options));
                let cloud = match opening.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                    Poll::Ready(Ok(cloud)) => cloud,
                    Poll::Ready(Err(e)) => return Some(format!(r#"{{"error":"{e}"}}"#)),
                    Poll::Pending => panic!("開くときに、待つところはないはず"),
                };
                let events = self.events.clone();
                cloud.on_change(move || events.borrow_mut().push(format!(r#"{{"t":"changed","cloud":{id}}}"#)));
                self.clouds.insert(id, Client { cloud: Rc::new(cloud), store, script });
                Some(self.state(id))
            }
            "pause" => {
                self.clouds.get(&id)?.script.paused.set(text(h, "on").as_deref() == Some("true"));
                Some(self.state(id))
            }
            // アプリが落ちたのと同じ。していたことは、その場で終わる
            "kill" => {
                self.tasks.retain(|_, t| t.cloud != id);
                self.clouds.remove(&id);
                Some(self.state(id))
            }
            // 1つの頼みごとだけを、待つのをやめる
            "cancel" => {
                self.tasks.remove(&whole(h, "task").unwrap_or_default());
                self.turn();
                Some(self.state(id))
            }
            "start" | "reply" | "sent" => {
                let client = self.clouds.get(&id)?;
                let script = client.script.clone();
                script.clock.with(|s| {
                    s.0 = whole(h, "now").unwrap_or_default();
                    s.1 = whole(h, "random").and_then(|n| u32::try_from(n).ok());
                });
                if op == "start" {
                    let args = Raw::parse(body).and_then(Raw::object).expect("JSON");
                    script.ids.borrow_mut().extend(texts(&args, "ids").iter().map(|id| from_hex(id)));
                    let task = whole(h, "task").unwrap_or_default();
                    let work = start(client.cloud.clone(), &client.store, args, task, &self.events);
                    let awake = Arc::new(Awake(AtomicBool::new(true)));
                    self.tasks.insert(whole(h, "task").unwrap_or_default(), Task { cloud: id, work, awake });
                } else if let Some(call) = self.calls.borrow_mut().get_mut(&whole(h, "call").unwrap_or_default()) {
                    if op == "sent" {
                        call.sent.as_ref().expect("部分").set(whole(h, "bytes").unwrap_or_default().unsigned_abs());
                    } else {
                        let status = whole(h, "status").and_then(|n| u16::try_from(n).ok());
                        call.answer = Some(status.map_or(Err(Offline), |status| {
                            Ok(Answer { status: Some(status), body: body.into(), server: text(h, "server") })
                        }));
                    }
                    if let Some(waker) = call.waker.take() {
                        waker.wake();
                    }
                }
                self.turn();
                self.random = script.clock.with(|s| s.1);
                Some(self.state(id))
            }
            _ => panic!("知らない操作"),
        }
    }
    /// 進めるものがなくなるまで進める
    fn turn(&mut self) {
        loop {
            let ready: Vec<i64> = self.tasks.iter().filter(|(_, t)| t.awake.0.swap(false, Ordering::SeqCst)).map(|(id, _)| *id).collect();
            if ready.is_empty() {
                return;
            }
            for id in ready {
                let task = self.tasks.get_mut(&id).expect("ある");
                let waker = task.awake.clone().into();
                let Poll::Ready(done) = task.work.as_mut().poll(&mut Context::from_waker(&waker)) else { continue };
                self.tasks.remove(&id);
                let done = match done {
                    Ok(value) => format!(r#""value":{value}"#),
                    Err(e) => format!(r#""error":"{e}""#),
                };
                self.events.borrow_mut().push(format!(r#"{{"t":"done","task":{id},{done}}}"#));
            }
        }
    }
    fn state(&self, id: i64) -> String {
        let cloud = self.clouds.get(&id).map(|c| &c.cloud);
        let person = cloud.and_then(|c| c.person()).map_or("null".into(), |p| string(&p));
        let events = std::mem::take(&mut *self.events.borrow_mut()).join(",");
        format!(r#"{{"person":{person},"rebuilt":{},"events":[{events}]}}"#, cloud.is_some_and(|c| c.rebuilt()))
    }
}

/// 渡したファイルが元の場所に戻らなかったときは、いまある場所も伝える
fn placed(done: std::result::Result<String, PlaceError>) -> Result<String> {
    match done {
        Err(PlaceError { code, left: Some(left) }) => {
            Ok(format!(r#"{{"error":"{}","left":{}}}"#, code.as_str(), string(&left.to_string_lossy())))
        }
        done => Ok(done?),
    }
}

fn string(s: &str) -> String {
    let mut out = String::new();
    push_string(&mut out, s);
    out
}
fn list<T>(all: impl IntoIterator<Item = T>, one: impl Fn(T) -> String) -> String {
    format!("[{}]", all.into_iter().map(one).collect::<Vec<_>>().join(","))
}
fn optional(v: Option<i64>) -> String {
    v.map_or("null".into(), |v| v.to_string())
}

/// 頼まれたことを始める
fn start(cloud: Rc<Cloud>, store: &Rc<Store>, args: Object<'_>, task: i64, events: &Events) -> Later<'static, Result<String>> {
    let text = |key: &str| text(&args, key).unwrap_or_default();
    let maybe = |key: &str| crate::text(&args, key);
    let (group, id, key, service) = (text("group"), text("id"), text("key"), maybe("service"));
    let scope = Scope::parse(&text("scope")).unwrap_or(Scope::Private);
    let before = whole(&args, "before");
    let nothing = |()| "null".to_string();
    match text("do").as_str() {
        "register" => {
            let (code, name) = (text("code"), text("name"));
            Box::pin(async move { cloud.register(&code, &name).await.map(nothing) })
        }
        "forget" => Box::pin(async move { Ok((cloud.forget().await? == Forgot::All).to_string()) }),
        "sync" => Box::pin(async move { Ok(outcome(cloud.sync().await)) }),
        "run" => {
            let every = whole(&args, "every").unwrap_or_default().unsigned_abs();
            Box::pin(async move { match cloud.run(every).await {} })
        }
        "groups" => Box::pin(async move { Ok(list(cloud.groups(&service.unwrap_or_default())?, |g| group_json(&g))) }),
        "items" => Box::pin(async move {
            let mut out = Vec::new();
            for g in cloud.groups(&service.unwrap_or_default())? {
                if group.is_empty() || g.group == group {
                    cloud.each_item(&g.group, |i| out.push(item_json(&g, &i)))?;
                }
            }
            Ok(format!("[{}]", out.join(",")))
        }),
        "item" => {
            // どのサービスのまとまりか。送る前のものは、送信待ちにだけある
            let sql = "SELECT service FROM groups WHERE k = ?1 UNION SELECT service FROM outbox WHERE group_id = ?1 LIMIT 1";
            let service: Option<String> = store.raw.query_row(sql, [&group], |r| r.get(0)).ok();
            Box::pin(async move {
                Ok(match cloud.item(&group, &id)? {
                    Presence::Here(i) => {
                        // まとまりのことも付けて、TypeScript 版と同じ形にする
                        let g = cloud.groups(&service.unwrap_or_default())?.into_iter().find(|g| g.group == group).expect("見えている");
                        format!(r#"{{"state":"here","item":{}}}"#, item_json(&g, &i))
                    }
                    Presence::Removed { pending } => format!(r#"{{"state":"removed","pending":{pending}}}"#),
                    Presence::Unknown(why) => {
                        let why = match why {
                            Unknown::Hidden => "hidden",
                            Unknown::Receiving => "receiving",
                            Unknown::Missing => "missing",
                        };
                        format!(r#"{{"state":"unknown","why":"{why}"}}"#)
                    }
                })
            })
        }
        "states" => Box::pin(async move {
            let mut out = Vec::new();
            let whole = cloud.each_state(&group, |id, ver| out.push(format!("[{},{}]", string(id), ver.map_or("null".into(), string))))?;
            Ok(format!(r#"{{"whole":{whole},"states":[{}]}}"#, out.join(",")))
        }),
        "removed" => Box::pin(async move {
            let mut out = Vec::new();
            let whole = cloud.each_removed(&group, |id, ver, was| {
                out.push(format!("[{},{},{}]", string(id), string(ver), was.map_or("null".into(), string)));
            })?;
            Ok(format!(r#"{{"whole":{whole},"removed":[{}]}}"#, out.join(",")))
        }),
        "pendingCount" => Box::pin(async move { Ok(cloud.pending_count()?.to_string()) }),
        "write" => {
            let changes: Vec<Written> =
                args.get("changes").and_then(|v| v.array(usize::MAX)).unwrap_or_default().into_iter().map(written).collect();
            Box::pin(async move {
                let wrote = cloud
                    .write(|w| {
                        let mut made: Vec<String> = Vec::new();
                        for c in changes {
                            // 「#0」は、この書き込みの中で作った、まとまりか版
                            let known =
                                |s: String| s.strip_prefix('#').map(|n| made[n.parse::<usize>().expect("番号")].clone()).unwrap_or(s);
                            let (group, seen) = (known(c.group), c.seen.map(known));
                            match c.kind.as_str() {
                                "createGroup" => made.push(w.create_group(&c.service, c.scope)),
                                "put" => made.push(w.put(&group, &c.id, &c.data, &c.files)),
                                "putIf" => made.push(w.put_if(&group, &c.id, &c.data, &c.files, seen.as_deref())),
                                "removeIf" => w.remove_if(&group, &c.id, &seen.expect("版")),
                                "removeIfAs" => w.remove_if_as(&group, &c.id, &seen.expect("版"), &c.uid),
                                "remove" => w.remove(&group, &c.id),
                                _ => w.share(&group, c.scope),
                            }
                        }
                        made
                    })
                    .await;
                match wrote {
                    Err(e) if !e.changed.is_empty() => {
                        let one = |c: &Changed| format!(r#"{{"group":{},"id":{}}}"#, string(&c.group), string(&c.id));
                        Ok(format!(r#"{{"changed":{}}}"#, list(&e.changed, one)))
                    }
                    wrote => Ok(list(wrote?, |g| string(&g))),
                }
            })
        }
        "held" => Box::pin(async move {
            let mut out = Vec::new();
            cloud.each_held(service.as_deref(), |h| out.push(held_json(&h)))?;
            Ok(format!("[{}]", out.join(",")))
        }),
        "blockedShares" => Box::pin(async move { Ok(list(cloud.blocked_shares(service.as_deref())?, |g| string(&g))) }),
        "resendHeld" => Box::pin(async move { cloud.resend_held(&key, scope).await.map(nothing) }),
        "saveHeldAsNew" => {
            // 書き直した中身は、試験の側が先に作ってある
            let data = maybe("data");
            Box::pin(async move {
                Ok(string(&match data {
                    Some(data) => cloud.save_held_as_new_with(&key, |_: &str, _: &[NewFile]| data).await?,
                    None => cloud.save_held_as_new(&key).await?,
                }))
            })
        }
        "addFile" => {
            let bytes = from_hex(&text("hex"));
            Box::pin(async move { Ok(string(&cloud.add_file(&group, Cursor::new(bytes)).await?)) })
        }
        // Rust 版だけにあるもの（client/src/folder.rs）
        "staging" => Box::pin(async move { Ok(string(&cloud.staging().await?.to_string_lossy())) }),
        "addPlaced" => {
            let path = PathBuf::from(text("path"));
            Box::pin(async move { placed(cloud.add_placed(&group, &path).await.map(|a| added_json(&a))) })
        }
        "giveFile" => {
            let path = PathBuf::from(text("path"));
            Box::pin(async move { placed(cloud.give_file(&group, &id, &path).await.map(|p| p.to_string())) })
        }
        "fileHashes" => Box::pin(async move {
            let mut out = Vec::new();
            for g in cloud.groups(&service.unwrap_or_default())?.into_iter().filter(|g| g.group == group) {
                cloud.each_item(&g.group, |i| {
                    for f in i.files {
                        out.push(format!("[{},{}]", string(&f.id), f.hash.as_deref().map_or("null".into(), string)));
                    }
                })?;
            }
            Ok(format!("[{}]", out.join(",")))
        }),
        "openFile" | "saveFile" => {
            let from = args.get("ref").and_then(Raw::object).map(|r| FileRef {
                id: crate::text(&r, "id").unwrap_or_default(),
                size: whole(&r, "size").unwrap_or_default(),
                hash: crate::text(&r, "hash").unwrap_or_default(),
                missing: r.get("missing").is_some_and(Raw::truthy),
            });
            let to = maybe("to").map(PathBuf::from);
            let events = events.clone();
            let progress: Progress = Rc::new(move |done, size| {
                events.borrow_mut().push(format!(r#"{{"t":"progress","task":{task},"done":{done},"size":{size}}}"#));
            });
            Box::pin(async move {
                Ok(match to {
                    Some(to) => added_json(&cloud.save_file(&group, &id, from.as_ref(), &to, Some(progress)).await?),
                    None => string(&read_all(cloud.open_file(&group, &id, from.as_ref(), Some(progress)).await?)),
                })
            })
        }
        "stopFile" => Box::pin(async move { Ok(cloud.stop_file(&group, &id).await?.to_string()) }),
        "files" => Box::pin(async move { Ok(list(cloud.files(Some(group.as_str()).filter(|g| !g.is_empty()))?, |f| file_json(&f))) }),
        "sendFiles" => Box::pin(async move { Ok(outcome(cloud.send_files().await)) }),
        "fileUsage" => Box::pin(async move {
            let u = cloud.file_usage().await?;
            Ok(format!(r#"{{"used":{},"limit":{}}}"#, u.used, u.limit))
        }),
        "discardHeld" => Box::pin(async move { cloud.discard_held(&key).await.map(nothing) }),
        "history" => Box::pin(async move {
            let h = cloud.history(&group, &id, before).await?;
            Ok(format!(r#"{{"versions":{},"next":{}}}"#, list(&h.versions, |v| format!("{{{}}}", version_json(v))), optional(h.next)))
        }),
        "trash" => Box::pin(async move {
            let t = cloud.trash(before).await?;
            let one = |t: &eiscloud_client::Trashed| {
                format!(r#"{{{},"service":{},"deletedAt":{}}}"#, version_json(&t.version), string(&t.service), t.deleted_at)
            };
            Ok(format!(r#"{{"items":{},"next":{}}}"#, list(&t.items, one), optional(t.next)))
        }),
        "restore" => {
            let version = Version {
                group,
                id,
                ver: String::new(),
                data: args.get("data").and_then(|v| v.rewrite(100)).unwrap_or_default(),
                stamp: 0,
                rev: 0,
                person: String::new(),
                lost: false,
                owner_only: false,
                files: texts(&args, "files").into_iter().map(|id| FileRef { id, size: 0, hash: String::new(), missing: false }).collect(),
            };
            Box::pin(async move { cloud.restore(&version, scope).await.map(nothing) })
        }
        "me" => Box::pin(async move {
            let me = cloud.me().await?;
            let person = |p: &eiscloud_client::Person| format!(r#"{{"id":{},"name":{}}}"#, string(&p.id), string(&p.name));
            Ok(format!(
                r#"{{"person":{},"device":{},"admin":{},"people":{}}}"#,
                string(&me.person),
                string(&me.device),
                me.admin,
                list(&me.people, person)
            ))
        }),
        "devices" => Box::pin(async move {
            Ok(list(cloud.devices().await?, |d| {
                format!(
                    r#"{{"id":{},"person":{},"name":{},"createdAt":{}}}"#,
                    string(&d.id),
                    string(&d.person),
                    string(&d.name),
                    d.created_at
                )
            }))
        }),
        "removeDevice" => Box::pin(async move { cloud.remove_device(&id).await.map(nothing) }),
        "addPerson" => {
            let name = text("name");
            Box::pin(async move {
                let p = cloud.add_person(&name).await?;
                Ok(format!(r#"{{"id":{},"name":{}}}"#, string(&p.id), string(&p.name)))
            })
        }
        "issueCode" => Box::pin(async move {
            let (code, expires) = cloud.issue_code(&id).await?;
            Ok(format!(r#"{{"code":{},"person":{},"expiresAt":{expires}}}"#, string(&code), string(&id)))
        }),
        other => panic!("知らない操作 {other}"),
    }
}

fn outcome(o: Outcome) -> String {
    string(match o {
        Outcome::Ok => "ok",
        Outcome::Offline => "offline",
        Outcome::Unregistered => "unregistered",
        Outcome::Error => "error",
    })
}
fn added_json(a: &Added) -> String {
    format!(r#"{{"id":{},"size":{},"hash":{}}}"#, string(&a.id), a.size, string(&a.hash))
}
fn file_json(f: &FileView) -> String {
    let state = match f.state {
        FileState::Waiting => "waiting",
        FileState::Sending => "sending",
        FileState::Receiving => "receiving",
        FileState::Here => "here",
    };
    let error = f.error.map_or("null".into(), |e| string(e.as_str()));
    let [group, id] = [&f.group, &f.id].map(|v| string(v));
    format!(r#"{{"group":{group},"id":{id},"size":{},"error":{error},"done":{},"state":"{state}"}}"#, f.size, f.done)
}

struct Written {
    kind: String,
    group: String,
    id: String,
    service: String,
    data: String,
    scope: Scope,
    files: Vec<String>,
    seen: Option<String>,
    uid: String,
}
fn written(v: Raw<'_>) -> Written {
    let o = v.object().expect("JSON");
    let get = |key: &str| text(&o, key).unwrap_or_default();
    Written {
        kind: get("kind"),
        group: get("group"),
        id: get("id"),
        service: get("service"),
        // 中身は、文字にした JSON のまま受け取る
        data: get("data"),
        scope: Scope::parse(&get("scope")).unwrap_or(Scope::Private),
        files: texts(&o, "files"),
        seen: text(&o, "seen"),
        uid: get("uid"),
    }
}
fn texts(o: &Object<'_>, key: &str) -> Vec<String> {
    let all = o.get(key).and_then(|v| v.array(usize::MAX)).unwrap_or_default();
    all.into_iter().filter_map(|v| Some(v.string()?.into_owned())).collect()
}

fn group_json(g: &GroupView) -> String {
    let [group, service, owner] = [&g.group, &g.service, &g.owner].map(|v| string(v));
    format!(r#"{{"group":{group},"service":{service},"owner":{owner},"mine":{},"scope":"{}"}}"#, g.mine, g.scope.as_str())
}
fn item_json(g: &GroupView, i: &ItemView) -> String {
    let [group, service, owner, id] = [&g.group, &g.service, &g.owner, &i.id].map(|v| string(v));
    let mut out = format!(
        r#"{{"group":{group},"id":{id},"data":{},"ver":{},"service":{service},"owner":{owner},"scope":"{}","updatedAt":{},"pending":{}"#,
        i.data,
        string(&i.ver),
        g.scope.as_str(),
        i.updated_at,
        i.pending
    );
    if !i.files.is_empty() {
        let one =
            |f: &eiscloud_client::ItemFile| format!(r#"{{"id":{},"size":{},"missing":{}}}"#, string(&f.id), optional(f.size), f.missing);
        let _ = write!(out, r#","files":{}"#, list(&i.files, one));
    }
    out + "}"
}
fn held_json(h: &Held) -> String {
    let [key, service, group, id] = [&h.key, &h.service, &h.group, &h.id].map(|v| string(v));
    let files = if h.files.is_empty() { String::new() } else { format!(r#","files":{}"#, list(&h.files, |f| string(f))) };
    format!(
        r#"{{"k":{key},"kind":"put","service":{service},"group":{group},"id":{id},"data":{},"scope":"{}","reason":"{}","wroteAt":{}{files}}}"#,
        h.data,
        h.scope.as_str(),
        Error(h.reason),
        h.wrote_at
    )
}
fn version_json(v: &Version) -> String {
    let [group, id, ver, person] = [&v.group, &v.id, &v.ver, &v.person].map(|v| string(v));
    let mut out = format!(
        r#""group":{group},"id":{id},"ver":{ver},"data":{},"stamp":{},"rev":{},"person":{person},"lost":{},"ownerOnly":{}"#,
        v.data, v.stamp, v.rev, v.lost, v.owner_only
    );
    if !v.files.is_empty() {
        let one =
            |f: &FileRef| format!(r#"{{"id":{},"size":{},"hash":{},"missing":{}}}"#, string(&f.id), f.size, string(&f.hash), f.missing);
        let _ = write!(out, r#","files":{}"#, list(&v.files, one));
    }
    out
}

// ---- 手元の記録を、TypeScript 版の表（src/client/store.ts）の形で見る、入れ替える ----

/// SQLite の json() は、中身の文字を変えない
const FILES_OF_ITEM: &str = "(SELECT json_group_array(json_object('id', id, 'size', size, 'hash', hash, 'missing', json(iif(missing, 'true', 'false'))) ORDER BY pos)
  FROM refs r WHERE r.group_id = t.group_id AND r.item = t.id HAVING count(*) > 0)";

/// 項目がない所は null にして返す。どれが「ない」かは、試験の側が決める
fn dump(store: &Store, table: &str) -> String {
    let flag = |name: &str| format!("json(iif({name}, 'true', 'false'))");
    let (row, order) = match table {
        // wiped は Rust 版だけの印。TypeScript 版の表と比べるので、出さない
        "meta" => ("'k', k, 'v', json(v)".to_string(), "k"),
        "groups" => (
            format!(
                "'k', k, 'service', service, 'owner', owner, 'scope', scope, 'stamp', stamp, 'seq', seq, 'rev', rev, 'ready', {}, 'mark', mark",
                flag("ready")
            ),
            "k",
        ),
        "items" => (
            format!(
                "'k', group_id || '/' || id, 'group', group_id, 'id', id, 'deleted', {}, 'data', json((SELECT data FROM contents c WHERE c.n = t.n)), 'ver', ver, 'stamp', stamp,
                 'rev', rev, 'born', born, 'seq', seq, 'was', was, 'known', known, 'mark', mark, 'foreign', iif(other, json('true'), NULL),
                 'files', json({FILES_OF_ITEM})",
                flag("deleted")
            ),
            "group_id || '/' || id",
        ),
        "outbox" => (
            format!(
                "'k', k, 'service', service, 'tried', {}, 'since', since, 'misses', nullif(misses, 0),
                 'shown', json((SELECT json_group_array(json_array(id, ver) ORDER BY pos) FROM outbox_shown s WHERE s.k = t.k)),
                 'op', json(CASE kind
                   WHEN 'group' THEN json_object('kind', kind, 'uid', uid, 'group', group_id, 'at', at, 'service', service)
                   WHEN 'share' THEN json_object('kind', kind, 'uid', uid, 'group', group_id, 'at', at, 'scope', scope, 'base', base, 'seen', seen,
                     'cancels', json(cancels))
                   WHEN 'delete' THEN json_object('kind', kind, 'uid', uid, 'group', group_id, 'at', at, 'id', id, 'base', base, 'baseVer', base_ver)
                   ELSE json_object('kind', kind, 'uid', uid, 'group', group_id, 'at', at, 'id', id, 'data', json(data), 'scope', scope, 'base', base,
                     'baseVer', base_ver, 'files', json((SELECT json_group_array(id ORDER BY pos) FROM outbox_files f WHERE f.k = t.k)))
                   END)",
                flag("tried")
            ),
            "k",
        ),
        "held" => (
            "'k', k, 'kind', kind, 'service', service, 'group', group_id, 'id', id, 'data', json(data), 'scope', scope, 'reason', reason,
             'wroteAt', wrote_at, 'files', json((SELECT json_group_array(id ORDER BY pos) FROM held_files f WHERE f.k = t.k))"
                .to_string(),
            "k",
        ),
        "files" => (
            format!(
                "'k', group_id || '/' || id, 'group', group_id, 'id', id, 'size', size, 'hash', hash, 'state', state, 'body', body, 'added', {},
                 'at', at, 'sent', sent, 'resend', {}, 'ask', {}, 'denied', {}, 'lost', lost, 'gone', {}, 'check', {}, 'error', error",
                flag("added"),
                flag("resend"),
                flag("ask"),
                flag("denied"),
                flag("gone"),
                flag("checking")
            ),
            "group_id || '/' || id",
        ),
        _ => return "[]".into(),
    };
    let only = if table == "meta" { "WHERE k <> 'wiped'" } else { "" };
    let sql = format!("SELECT json_group_array(json_object({row}) ORDER BY {order}) FROM {table} t {only}");
    store.raw.prepare_cached(&sql).and_then(|mut s| s.query_row([], |r| r.get(0))).expect("表を読む")
}

/// 渡した表だけを、丸ごと入れ替える
fn load(store: &Store, tables: &str) {
    let raw = &store.raw;
    raw.execute_batch("BEGIN").expect("始める");
    let tables_json = Raw::parse(tables).and_then(Raw::object).expect("JSON");
    for (table, sqls) in LOAD {
        let Some(rows) = tables_json.get(table) else { continue };
        let rows = rows.rewrite(200).expect("JSON");
        raw.prepare_cached(&format!("DELETE FROM {table}")).and_then(|mut s| s.execute([])).expect("空にする");
        for sql in sqls {
            raw.prepare_cached(sql).and_then(|mut s| s.execute([&rows])).expect("入れる");
        }
    }
    raw.execute_batch("COMMIT").expect("終える");
}
const LOAD: [(&str, &[&str]); 5] = [
    ("meta", &["INSERT INTO meta SELECT value->>'k', value->'v' FROM json_each(?)"]),
    (
        "groups",
        &["INSERT INTO groups SELECT value->>'k', value->>'service', value->>'owner', value->>'scope', value->>'stamp', value->>'seq',
             value->>'rev', value->>'ready', value->>'mark' FROM json_each(?)"],
    ),
    (
        "items",
        &[
            "INSERT INTO items SELECT key + 1, value->>'group', value->>'id', value->>'deleted', value->>'ver', value->>'stamp',
               value->>'rev', value->>'born', value->>'seq', value->>'was', value->>'known', value->>'mark', coalesce(value->>'foreign', 0)
             FROM json_each(?)",
            "INSERT INTO contents SELECT key + 1, value->'data' FROM json_each(?)",
            "INSERT INTO refs SELECT i.value->>'group', i.value->>'id', f.key, f.value->>'id', f.value->>'size', f.value->>'hash',
               f.value->>'missing' FROM json_each(?) i, json_each(i.value, '$.files') f",
        ],
    ),
    (
        "outbox",
        &[
            "INSERT INTO outbox SELECT value->>'k', value->>'$.op.uid', value->>'$.op.kind', value->>'service', value->>'$.op.group',
               value->>'$.op.at', value->>'$.op.id', value->'$.op.data', value->>'$.op.scope', value->>'$.op.base', value->>'$.op.baseVer',
               value->>'$.op.seen', value->'$.op.cancels', value->>'tried', value->>'since', coalesce(value->>'misses', 0) FROM json_each(?)",
            "INSERT INTO outbox_files SELECT o.value->>'k', f.key, f.value FROM json_each(?) o, json_each(o.value, '$.op.files') f",
            "INSERT INTO outbox_shown SELECT o.value->>'k', s.value->>0, s.value->>1, s.key + 1 FROM json_each(?) o, json_each(o.value, '$.shown') s",
        ],
    ),
    (
        "held",
        &[
            "INSERT INTO held SELECT value->>'k', value->>'kind', value->>'service', value->>'group', value->>'id', value->'data',
               value->>'scope', value->>'reason', value->>'wroteAt' FROM json_each(?)",
            "INSERT INTO held_files SELECT h.value->>'k', f.key, f.value FROM json_each(?) h, json_each(h.value, '$.files') f",
        ],
    ),
];

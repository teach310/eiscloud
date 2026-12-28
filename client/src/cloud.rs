use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rusqlite::{Row, params};
use tokio::sync::oneshot;

use crate::enqueue::{Change, Queue, view};
use crate::error::{Code, Error, Result};
use crate::json::Raw;
use crate::outside::{Net, Outside, Reply, new_id};
use crate::protocol::{OPS_PER_REQUEST, SERVERS, Scope, owner_of};
use crate::receive::Receiver;
use crate::recover::refs;
use crate::store::{Forgot, Store, Tx};
use crate::wire::{Account, Device, Fields, FileRef, History, Json, Me, Person, Trash, Version};

/// 1回に送る量の目安。サーバーが受け取る上限より、十分小さくする
pub(crate) const SEND_BYTES: usize = 768 * 1024;

#[derive(Clone, Copy)]
pub struct Options {
    /// 同じ件を続けて書いたとき、まだ送っていない分を1つにまとめる長さ（ミリ秒）
    pub merge_ms: i64,
}
impl Default for Options {
    fn default() -> Options {
        Options { merge_ms: 60_000 }
    }
}

/// 同期の結果
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Offline,
    /// 登録していないか、外された
    Unregistered,
    Error,
}
impl From<Error> for Outcome {
    fn from(e: Error) -> Outcome {
        match e.0 {
            Code::Offline => Outcome::Offline,
            Code::Unregistered => Outcome::Unregistered,
            _ => Outcome::Error,
        }
    }
}

#[derive(Clone)]
pub struct GroupView {
    pub group: String,
    pub service: String,
    pub owner: String,
    pub mine: bool,
    pub scope: Scope,
}
/// 画面に出す1件。まだ送れていない変更を重ねてある
pub struct ItemView {
    pub id: String,
    /// JSON
    pub data: String,
    /// 書いた時刻
    pub updated_at: i64,
    /// まだ送れていない変更がある
    pub pending: bool,
    pub files: Vec<ItemFile>,
}
pub struct ItemFile {
    pub id: String,
    /// まだ送っていないファイルが端末にもなければ、分からない
    pub size: Option<i64>,
    /// 中身がサーバーにない
    pub missing: bool,
}
/// クラウドに入れられず、この端末だけに残っている、自分が書いた分
pub struct Held {
    pub key: String,
    pub service: String,
    pub group: String,
    pub id: String,
    /// JSON
    pub data: String,
    /// 書いたときの共有の状態
    pub scope: Scope,
    pub reason: Code,
    pub wrote_at: i64,
    pub files: Vec<String>,
}

/// まとめて書くもの
pub struct Writer<'a> {
    person: &'a str,
    new_id: &'a dyn Fn() -> String,
    changes: Vec<Change>,
}
impl Writer<'_> {
    pub fn create_group(&mut self, service: &str, scope: Scope) -> String {
        let group = format!("{}.{}", self.person, (self.new_id)());
        self.changes.push(Change::Group { group: group.clone(), service: service.into() });
        if scope == Scope::Family {
            self.share(&group, scope);
        }
        group
    }
    /// data は JSON。files は、この版が使うファイルを全部。書き直すときも、使い続けるものは毎回渡す
    pub fn put(&mut self, group: &str, id: &str, data: &str, files: &[String]) {
        let (group, id, data) = (group.into(), id.into(), data.into());
        self.changes.push(Change::Put { group, id, data, approved: None, files: files.to_vec() });
    }
    pub fn remove(&mut self, group: &str, id: &str) {
        self.changes.push(Change::Delete { group: group.into(), id: id.into() });
    }
    /// 共有を切り替える。持ち主だけができる
    pub fn share(&mut self, group: &str, scope: Scope) {
        self.changes.push(Change::Share { group: group.into(), scope });
    }
}

type Listener = Rc<dyn Fn()>;

/// 1つの端末。1つのスレッドの中で使い、同時にいくつ呼んでもよい
pub struct Cloud {
    pub(crate) store: Rc<Store>,
    net: Rc<dyn Net>,
    outside: Rc<dyn Outside>,
    options: Options,
    me: RefCell<Option<Account>>,
    rebuilt: Cell<bool>,
    listener: RefCell<Option<Listener>>,
    /// 同期の最中なら、終わりを待っている呼び出し
    running: RefCell<Option<Vec<oneshot::Sender<Outcome>>>>,
    again: Cell<bool>,
}

impl Cloud {
    pub fn open(store: Rc<Store>, net: Rc<dyn Net>, outside: Rc<dyn Outside>, options: Options) -> Result<Cloud> {
        let me = store.read(|tx| tx.account())?;
        Ok(Cloud {
            store,
            net,
            outside,
            options,
            me: RefCell::new(me),
            rebuilt: Cell::new(false),
            listener: RefCell::new(None),
            running: RefCell::new(None),
            again: Cell::new(false),
        })
    }

    // ---- 登録 ----

    fn me_now(&self) -> Result<Account> {
        Ok(self.me.borrow().clone().ok_or(Code::Unregistered)?)
    }
    /// 登録が key のままのときだけ書く。変わっていたら何も書かずに断る。
    /// 消したあとのデータに、送信中だった返事や、別の [`Cloud`] の書き込みが混ざるのを防ぐ
    pub(crate) fn write_as<T>(&self, key: &str, work: impl FnOnce(&Tx<'_>) -> Result<T>) -> Result<T> {
        self.store.tx(|tx| if tx.account()?.is_some_and(|me| me.key == key) { work(tx) } else { Err(Code::Unregistered.into()) })
    }

    pub fn person(&self) -> Option<String> {
        self.me.borrow().as_ref().map(|me| me.person.clone())
    }
    /// サーバーが作り直されていて、この端末の登録がなくなっている。登録し直すと、端末のデータがサーバーに戻る。
    /// 同期の結果が [`Outcome::Unregistered`] のときに見る。false なら、この端末が外されたか、サーバーを登録より前の控えに戻した
    pub fn rebuilt(&self) -> bool {
        self.rebuilt.get()
    }

    /// 番号でこの端末を登録する。外されたあとや、サーバーが作り直されたあとに登録し直しても、端末に残っているデータはそのまま使う
    pub async fn register(&self, code: &str, device_name: &str) -> Result<()> {
        let last = self.store.read(|tx| tx.account())?;
        let servers: Vec<&str> = last.iter().flat_map(|l| [&l.server].into_iter().chain(&l.past)).map(String::as_str).collect();
        let body = Json::new()
            .text("code", code)
            .text("name", device_name)
            .maybe("person", last.as_ref().map(|l| l.person.as_str()))
            .maybe("secret", last.as_ref().map(|l| l.secret.as_str()))
            .texts("servers", &servers)
            .end();
        let reply = self.call("/v1/register", body, None).await?;
        let refused = match reply.status {
            200 => None,
            401 => Some(Code::BadCode),
            429 => Some(Code::TryLater),
            409 => Some(match Fields::parse(&reply.body)?.text("error")?.as_str() {
                "no_person" => Code::NoPerson,
                "person_exists" => Code::PersonExists,
                "person_taken" => Code::PersonTaken,
                "wrong_person" => Code::WrongPerson,
                _ => Code::Server,
            }),
            _ => Some(Code::Server),
        };
        if let Some(code) = refused {
            return Err(code.into());
        }
        let mut me = Account::parse(&reply.body).ok_or(Code::Server)?;
        me.past = servers.into_iter().filter(|s| *s != me.server).take(SERVERS - 1).map(String::from).collect();
        let bad = self.store.tx(|tx| {
            if let Some(before) = tx.account()? {
                if before.person != me.person {
                    return Ok(Some(Code::WrongPerson));
                }
                // 同じ ID でも、秘密が違えば、別の人が引き継いだもの。つなぐと、この端末の「自分だけ」が渡ってしまう
                if before.secret != me.secret {
                    return Ok(Some(Code::PersonTaken));
                }
                if before.server != me.server {
                    // 前のサーバーの番号を「ここまで見た」として送ると、作り直したあとに前のサーバーの控えが見つかって戻したとき、
                    // 見ていない版まで見たことになり、消した件と一緒に消える。何を見たかは、版の名前だけで伝える
                    tx.run("UPDATE items SET other = 1", [])?;
                    tx.run("UPDATE outbox SET base = 0 WHERE kind IN ('put', 'delete')", [])?;
                }
            }
            tx.set_account(&me)?;
            Ok(None)
        })?;
        if let Some(code) = bad {
            // 届かなくても、管理する人が外せる
            let _ = self.call("/v1/devices/remove", Json::new().text("device", &me.device).end(), Some(&me.key)).await;
            return Err(code.into());
        }
        *self.me.borrow_mut() = Some(me);
        self.rebuilt.set(false);
        self.changed();
        Ok(())
    }

    /// この端末に残っているものを全部消す。送れていない変更と、送れなかった分も消える。置き場がいっぱいでも消せる
    pub async fn forget(&self) -> Result<Forgot> {
        let forgot = self.store.erase()?;
        *self.me.borrow_mut() = None;
        self.changed();
        Ok(forgot)
    }

    // ---- 読む ----

    pub fn groups(&self, service: &str) -> Result<Vec<GroupView>> {
        let person = self.person().unwrap_or_default();
        self.store.read(|tx| {
            let mut out = Vec::new();
            let ids: Vec<String> = tx.all(
                "SELECT k FROM groups WHERE ready = 1 AND service = ?1
                 UNION SELECT group_id FROM outbox WHERE kind = 'group' AND service = ?1",
                [service],
                |r| r.get(0),
            )?;
            for id in ids {
                out.extend(view(tx, &person, &id)?.filter(|g| g.service == service));
            }
            Ok(out)
        })
    }

    /// まとまりの中の件を、1つずつ渡す。全部をメモリに載せない。each の中から、この [`Cloud`] を呼ばないこと
    pub fn each_item(&self, group: &str, mut each: impl FnMut(ItemView)) -> Result<()> {
        let person = self.person().unwrap_or_default();
        self.store.read(|tx| {
            if view(tx, &person, group)?.is_none() {
                return Ok(());
            }
            // 件ごとに、送信待ちの最後の変更が、届いた版を隠す
            let last = "SELECT max(k) FROM outbox o WHERE o.group_id = ?1 AND o.id = i.id";
            tx.each(
                &format!(
                    "SELECT i.id, c.data, i.stamp FROM items i JOIN contents c USING (n) WHERE i.group_id = ?1 AND i.deleted = 0 AND ({last}) IS NULL ORDER BY i.id"
                ),
                [group],
                |r| {
                    let id: String = r.get(0)?;
                    let files = refs(tx, group, &id)?.into_iter();
                    let files = files.map(|FileRef { id, size, missing, .. }| ItemFile { id, size: Some(size), missing }).collect();
                    each(ItemView { id, data: r.get(1)?, updated_at: r.get(2)?, pending: false, files });
                    Ok(true)
                },
            )?;
            // 番号だけを先に並べる。中身ごと並べ替えると、SQLite が中身を一時ファイルに書く
            let waiting: Vec<i64> = tx.all(
                "SELECT i.k FROM outbox i WHERE i.group_id = ?1 AND i.kind = 'put'
                 AND i.k = (SELECT max(k) FROM outbox o WHERE o.group_id = ?1 AND o.id = i.id) ORDER BY i.k",
                [group],
                |r| r.get(0),
            )?;
            for k in waiting {
                let read = |r: &Row<'_>| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?));
                let (id, data, updated_at) = tx.get("SELECT id, data, at FROM outbox WHERE k = ?", [k], read)?.ok_or(Code::Local)?;
                let files = pending_files(tx, group, &id, k)?;
                each(ItemView { id, data, updated_at, pending: true, files });
            }
            Ok(())
        })
    }

    /// まだ送れていない変更の数
    pub fn pending_count(&self) -> Result<i64> {
        self.store.read(|tx| Ok(tx.get("SELECT count(*) FROM outbox", [], |r| r.get(0))?.unwrap_or(0)))
    }

    /// 変わったら呼ぶ。同じ記録を使う別の [`Cloud`] が変えた分は、伝わらない
    pub fn on_change(&self, listener: impl Fn() + 'static) {
        *self.listener.borrow_mut() = Some(Rc::new(listener));
    }
    pub(crate) fn changed(&self) {
        // 呼んでいる間に、差し替えられてもよいように、借りたままにしない
        let listener = self.listener.borrow().clone();
        if let Some(listener) = listener {
            listener();
        }
    }

    // ---- 書く ----

    /// まとめて書く。fill の中で頼んだことは、端末の中では全部入るか、全部入らないかのどちらか。つながっていなくても書ける
    pub async fn write<T>(&self, fill: impl FnOnce(&mut Writer<'_>) -> T) -> Result<T> {
        let me = self.me_now()?;
        let new_id = || new_id(&*self.outside);
        let mut writer = Writer { person: &me.person, new_id: &new_id, changes: Vec::new() };
        let out = fill(&mut writer);
        let changes = writer.changes;
        self.commit(&me, None, |_| Ok(changes))?;
        Ok(out)
    }
    /// make は、書くものを、書くのと同じトランザクションの中で作る。used は、この書き込みで用が済む「送れなかった分」
    fn commit(&self, me: &Account, used: Option<&str>, make: impl FnOnce(&Tx<'_>) -> Result<Vec<Change>>) -> Result<()> {
        self.store.tx(|tx| {
            // 同じ人が別の Cloud で登録し直しただけなら、続けて書ける
            if tx.account()?.is_none_or(|now| now.person != me.person) {
                return Err(Code::Unregistered.into());
            }
            let changes = make(tx)?;
            let new_id = || new_id(&*self.outside);
            let queue = Queue { tx, person: &me.person, at: self.outside.now(), merge_ms: self.options.merge_ms, new_id: &new_id };
            queue.add(&changes)?;
            if let Some(used) = used {
                tx.run("DELETE FROM held WHERE k = ?", [used])?;
            }
            Ok(())
        })?;
        self.changed();
        Ok(())
    }

    // ---- 送れなかった分 ----

    /// クラウドに入れられず、この端末だけに残っている、自分が書いた分。本人が選ぶまで消えない。
    /// reason が `ScopeChanged` か `NoFile` なら [`Cloud::resend_held`]、`NotFound` なら [`Cloud::save_held_as_new`] で救える
    /// 1つずつ渡す。全部をメモリに載せない。each の中から、この [`Cloud`] を呼ばないこと
    pub fn each_held(&self, service: Option<&str>, mut each: impl FnMut(Held)) -> Result<()> {
        self.store.read(|tx| {
            let keys: Vec<String> =
                tx.all("SELECT k FROM held WHERE kind = 'put' AND (?1 IS NULL OR service = ?1) ORDER BY k", [service], |r| r.get(0))?;
            for k in &keys {
                each(held(tx, k)?.ok_or(Code::Local)?);
            }
            Ok(())
        })
    }
    /// 「家族にする」を取りやめたまとまり。押したときの画面になかった中身があったか、サーバーを控えから戻したので、
    /// 「自分だけ」のままにしてある。本人が中身を見て、もう一度共有すると共有される
    pub fn blocked_shares(&self, service: Option<&str>) -> Result<Vec<String>> {
        let sql = "SELECT group_id FROM held WHERE kind = 'share' AND (?1 IS NULL OR service = ?1) GROUP BY group_id ORDER BY min(k)";
        self.store.read(|tx| tx.all(sql, [service], |r| r.get(0)))
    }
    /// 元のまとまりに送り直す。scope には、本人が確認した「いまの共有の状態」を渡す。
    /// 実際と違えば送らない（家族に見えることを知らないまま送るのを防ぐ）
    pub async fn resend_held(&self, key: &str, scope: Scope) -> Result<()> {
        let h = self.store.read(|tx| held(tx, key))?.ok_or(Code::NotFound)?;
        if h.reason != Code::ScopeChanged && h.reason != Code::NoFile {
            return Err(h.reason.into());
        }
        self.commit_approved(h.group, h.id, h.data, scope, h.files, Some(key))
    }
    /// 新しい「自分だけ」のまとまりに入れ直す。新しいまとまりの ID を返す
    pub async fn save_held_as_new(&self, key: &str) -> Result<String> {
        let me = self.me_now()?;
        let group = format!("{}.{}", me.person, new_id(&*self.outside));
        self.commit(&me, Some(key), |tx| {
            let h = held(tx, key)?.ok_or(Code::NotFound)?;
            if !h.files.is_empty() {
                return Err(Code::Invalid.into());
            }
            Ok(vec![
                Change::Group { group: group.clone(), service: h.service },
                Change::Put { group: group.clone(), id: h.id, data: h.data, approved: None, files: Vec::new() },
            ])
        })?;
        Ok(group)
    }
    pub async fn discard_held(&self, key: &str) -> Result<()> {
        self.store.tx(|tx| tx.run("DELETE FROM held WHERE k = ?", [key]))?;
        self.changed();
        Ok(())
    }
    fn commit_approved(&self, group: String, id: String, data: String, scope: Scope, files: Vec<String>, used: Option<&str>) -> Result<()> {
        let me = self.me_now()?;
        self.commit(&me, used, |tx| {
            if view(tx, &me.person, &group)?.ok_or(Code::NotFound)?.scope != scope {
                return Err(Code::Scope.into());
            }
            Ok(vec![Change::Put { group, id, data, approved: Some(scope), files }])
        })
    }

    // ---- 履歴とゴミ箱（つながっているときだけ） ----

    pub async fn history(&self, group: &str, id: &str, before: Option<i64>) -> Result<History> {
        let body = Json::new().text("group", group).text("id", id);
        History::parse(&self.ask("/v1/history", number(body, "before", before).end()).await?)
    }
    pub async fn trash(&self, before: Option<i64>) -> Result<Trash> {
        Trash::parse(&self.ask("/v1/trash", number(Json::new(), "before", before).end()).await?)
    }
    /// 前の版や消したものを戻す。scope には、本人が確認した「いまの共有の状態」を渡す
    pub async fn restore(&self, version: &Version, scope: Scope) -> Result<()> {
        let files = version.files.iter().map(|f| f.id.clone()).collect();
        self.commit_approved(version.group.clone(), version.id.clone(), version.data.clone(), scope, files, None)
    }

    // ---- 人と端末 ----

    pub async fn me(&self) -> Result<Me> {
        Me::parse(&self.ask("/v1/me", "{}".into()).await?)
    }
    pub async fn devices(&self) -> Result<Vec<Device>> {
        Device::list(&self.ask("/v1/devices", "{}".into()).await?)
    }
    pub async fn remove_device(&self, device: &str) -> Result<()> {
        self.ask("/v1/devices/remove", Json::new().text("device", device).end()).await.map(drop)
    }
    pub async fn add_person(&self, name: &str) -> Result<Person> {
        Person::read(&Fields::parse(&self.ask("/v1/people/add", Json::new().text("name", name).end()).await?)?)
    }
    /// 登録番号と、その期限
    pub async fn issue_code(&self, person: &str) -> Result<(String, i64)> {
        let reply = self.ask("/v1/codes", Json::new().text("person", person).end()).await?;
        let f = Fields::parse(&reply)?;
        Ok((f.text("code")?, f.int("expiresAt")?))
    }

    pub(crate) async fn call(&self, path: &str, body: String, key: Option<&str>) -> Result<Reply> {
        let reply = self.net.call(path, key, body).await.map_err(|_| Code::Offline)?;
        if !Raw::parse(&reply.body).is_some_and(|v| v.is_object() || v.is_array()) {
            return Err(Code::Server.into());
        }
        // 待つ間に登録が変わっていたら、いまの登録のことではない
        let server = self.me.borrow().as_ref().filter(|me| key == Some(&me.key)).map(|me| me.server.clone());
        if let Some(server) = server {
            let rebuilt = reply.status == 401 && reply.server.as_ref().is_some_and(|s| !s.is_empty() && *s != server);
            if self.rebuilt.replace(rebuilt) != rebuilt {
                self.changed();
            }
        }
        Ok(reply)
    }
    async fn ask(&self, path: &str, body: String) -> Result<String> {
        let key = self.me_now()?.key;
        self.ask_as(path, body, &key).await
    }
    async fn ask_as(&self, path: &str, body: String, key: &str) -> Result<String> {
        let reply = self.call(path, body, Some(key)).await?;
        Err(match reply.status {
            200 => return Ok(reply.body),
            400 => Code::Invalid,
            401 => Code::Unregistered,
            403 => Code::Forbidden,
            404 => Code::NotFound,
            _ => Code::Server,
        }
        .into())
    }

    // ---- 同期 ----

    /// 送って、受け取る。動いている最中に呼ぶと、その時点までの変更も送り終えてから返る
    pub async fn sync(&self) -> Outcome {
        self.store.erase_rest();
        loop {
            let wait = self.running.borrow_mut().as_mut().map(|waiting| {
                let (tell, wait) = oneshot::channel();
                waiting.push(tell);
                wait
            });
            let Some(wait) = wait else { break };
            self.again.set(true);
            if let Ok(outcome) = wait.await {
                return outcome;
            }
            // 動かしていた呼び出しが、途中でやめた。代わりに動かす
        }
        /// どう終わっても、次の同期を始められるようにする
        struct Running<'a>(&'a Cloud);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.running.borrow_mut().take();
            }
        }
        *self.running.borrow_mut() = Some(Vec::new());
        let running = Running(self);
        let outcome = self.sync_all().await.map_or_else(Outcome::from, |()| Outcome::Ok);
        // 終わる判断と同じ瞬間に戻す。間に入った sync() を取りこぼさない
        let waiting = self.running.borrow_mut().take();
        drop(running);
        for tell in waiting.into_iter().flatten() {
            let _ = tell.send(outcome);
        }
        outcome
    }
    async fn sync_all(&self) -> Result<()> {
        loop {
            self.again.set(false);
            while self.round().await? {}
            if !self.again.get() {
                return Ok(());
            }
        }
    }

    /// 1往復。まだ続きがあれば true
    async fn round(&self) -> Result<bool> {
        let (me, token, batch) = self.store.tx(|tx| {
            // 別の Cloud が登録し直したり、全部消したりしていたら、それに合わせる
            let Some(me) = tx.account()? else { return Ok((None, None, Batch::default())) };
            let batch = batch(tx)?;
            for k in &batch.sent {
                tx.run("UPDATE outbox SET tried = 1 WHERE k = ? AND tried = 0", [k])?;
            }
            Ok((Some(me), tx.text("token")?, batch))
        })?;
        (*self.me.borrow_mut()).clone_from(&me);
        let Some(me) = me else {
            self.changed();
            return Err(Code::Unregistered.into());
        };
        let Batch { ops, sent, rest } = batch;
        let body = Json::new().maybe("token", token.as_deref()).int("now", self.outside.now()).raw("ops", &ops).raw("tab", "null").end();
        drop(ops);
        let reply = self.ask_as("/v1/sync", body, &me.key).await?;
        let res = Fields::parse(&reply)?;
        match res.text("status")?.as_str() {
            "ok" => {}
            "rewound" => {
                self.recover(&me, &token.ok_or(Code::Server)?).await?;
                return Ok(true);
            }
            "resync" => {
                self.restart_empty(&me, token.as_deref(), &res.text("token")?)?;
                return Ok(true);
            }
            _ => return Err(Code::Server.into()),
        }
        let received = self.write_as(&me.key, |tx| Receiver { tx, person: &me.person }.page(token.as_deref(), &res))?;
        let results = res.list("results")?.len();
        if results > 0 || !res.list("rows")?.is_empty() {
            self.changed();
        }
        // サーバーは、返事が大きくなりすぎると、途中までの結果だけを返す
        Ok(res.flag("more") || rest || results < sent.len() || !received)
    }
}

fn number(json: Json, key: &str, v: Option<i64>) -> Json {
    match v {
        Some(v) => json.int(key, v),
        None => json.raw(key, "null"),
    }
}

/// 送信待ちの変更が使うファイル。大きさは、前の版と同じものなら分かる
fn pending_files(tx: &Tx<'_>, group: &str, item: &str, k: i64) -> Result<Vec<ItemFile>> {
    tx.all(
        "SELECT f.id, r.size, coalesce(r.missing, 0) FROM outbox_files f
         LEFT JOIN refs r ON r.group_id = ?1 AND r.item = ?2 AND r.id = f.id WHERE f.k = ?3 GROUP BY f.pos ORDER BY f.pos",
        params![group, item, k],
        |r| Ok(ItemFile { id: r.get(0)?, size: r.get(1)?, missing: r.get(2)? }),
    )
}

fn held(tx: &Tx<'_>, key: &str) -> Result<Option<Held>> {
    let row = tx.get("SELECT service, group_id, id, data, scope, reason, wrote_at FROM held WHERE k = ? AND kind = 'put'", [key], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get(6)?))
    })?;
    let Some((service, group, id, data, scope, reason, wrote_at)) = row else { return Ok(None) };
    Ok(Some(Held {
        key: key.into(),
        service,
        group,
        id,
        data,
        scope: Scope::parse(&scope).ok_or(Code::Local)?,
        reason: crate::protocol::Status::parse(&reason).ok_or(Code::Local)?.into(),
        wrote_at,
        files: tx.all("SELECT id FROM held_files WHERE k = ? ORDER BY pos", [key], |r| r.get(0))?,
    }))
}

/// 1回に送る変更
struct Batch {
    /// JSON の配列
    ops: String,
    sent: Vec<i64>,
    /// まだ残っている
    rest: bool,
}
impl Default for Batch {
    fn default() -> Batch {
        Batch { ops: "[]".into(), sent: Vec::new(), rest: false }
    }
}
/// 送信待ちの先頭から、件数と量の上限まで
fn batch(tx: &Tx<'_>) -> Result<Batch> {
    let mut out = Batch { ops: "[".into(), ..Batch::default() };
    tx.each(
        "SELECT k, uid, kind, service, group_id, at, id, data, scope, base, base_ver, seen, cancels FROM outbox ORDER BY k",
        [],
        |r| {
            let (k, uid, kind, group): (i64, String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(4)?);
            let text = |n: usize| Ok::<_, Error>(r.get_ref(n)?.as_str_or_null().map_err(|_| Code::Local)?);
            let op = Json::new().text("uid", &uid).text("group", &group).int("at", r.get(5)?).text("kind", &kind);
            let op = match kind.as_str() {
                "group" => op.text("service", &r.get::<_, String>(3)?),
                "share" => {
                    let shown: Vec<String> = tx.all("SELECT ver FROM outbox_shown WHERE k = ? ORDER BY pos", [k], |r| r.get(0))?;
                    op.maybe("scope", text(8)?)
                        .int("base", r.get(9)?)
                        .maybe("seen", text(11)?)
                        .raw("cancels", text(12)?.ok_or(Code::Local)?)
                        .texts("shown", &shown)
                }
                _ => {
                    let op = op.maybe("id", text(6)?).int("base", r.get(9)?).maybe("baseVer", text(10)?);
                    if kind == "put" {
                        let files: Vec<String> = tx.all("SELECT id FROM outbox_files WHERE k = ? ORDER BY pos", [k], |r| r.get(0))?;
                        let op = op.raw("data", text(7)?.ok_or(Code::Local)?).maybe("scope", text(8)?);
                        if files.is_empty() { op } else { op.texts("files", &files) }
                    } else {
                        op
                    }
                }
            };
            let op = op.end();
            if !out.sent.is_empty() {
                if out.sent.len() >= OPS_PER_REQUEST || out.ops.len() + op.len() > SEND_BYTES {
                    out.rest = true;
                    return Ok(false);
                }
                out.ops.push(',');
            }
            out.ops.push_str(&op);
            out.sent.push(k);
            Ok(true)
        },
    )?;
    out.ops.push(']');
    Ok(out)
}

/// まとまりの持ち主
pub fn owner(group: &str) -> &str {
    owner_of(group)
}

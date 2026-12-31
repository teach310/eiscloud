use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::convert::Infallible;
use std::rc::Rc;

use rusqlite::{Row, params};
use tokio::sync::Notify;

use crate::enqueue::{Change, Queue, Seen, view};
use crate::error::{Code, Error, Result, WriteError};
use crate::files::{self, Files};
use crate::json::Raw;
use crate::once::{First, Once, first};
use crate::outside::{Net, Outside, Reply, away, entropy, hex, new_id};
use crate::protocol::{OPS_PER_REQUEST, PART_BYTES, SERVERS, Scope, owner_of};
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
    /// 端末に置くファイルの、全部の大きさの上限（バイト）。超えるときは、サーバーから取り直せるものを、古い順に捨てる
    pub keep_bytes: Option<u64>,
    /// ファイルを分けて送る大きさ。サーバーと同じにする
    pub part_bytes: u64,
    /// 送り終えたか、受け取ったファイルを、端末に残す。残さなければ、サーバーが預かり、使う件も入ったところで消す
    pub keep_files: bool,
}
impl Default for Options {
    fn default() -> Options {
        Options { merge_ms: 60_000, keep_bytes: None, part_bytes: PART_BYTES.unsigned_abs(), keep_files: true }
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
    /// いま見えている版。書き直すたびに変わる。まだ送れていない変更なら、その書き込みの版で、サーバーに入っても変わらない
    pub ver: String,
    /// 書いた時刻
    pub updated_at: i64,
    /// まだ送れていない変更がある
    pub pending: bool,
    pub files: Vec<ItemFile>,
}
/// 件があるか
pub enum Presence {
    Here(ItemView),
    /// 消した印を見た。pending は、この端末で消し、まだ送れていない
    Removed {
        pending: bool,
    },
    /// 消えたのか、見えないだけなのかが分からない
    Unknown(Unknown),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unknown {
    /// まとまりが見えない
    Hidden,
    /// まだ受け取り終えていない
    Receiving,
    /// 受け取り終えたが、件も、消した印もない
    Missing,
}
pub struct ItemFile {
    pub id: String,
    /// まだ送っていないファイルが端末にもなければ、分からない
    pub size: Option<i64>,
    /// 中身のハッシュ（[`crate::FileHash`]）。まだ計算していなければ、ない
    pub hash: Option<String>,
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
/// 入れ直したファイルの、前の ID と新しい ID
pub struct NewFile {
    pub old: String,
    /// 端末に中身がなければ、ない
    pub new: Option<String>,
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
    /// data は JSON。files は、この版が使うファイルを全部。書き直すときも、使い続けるものは毎回渡す。書いた版を返す
    pub fn put(&mut self, group: &str, id: &str, data: &str, files: &[String]) -> String {
        self.push(group, id, data, files, Seen::Any)
    }
    pub fn remove(&mut self, group: &str, id: &str) {
        self.changes.push(Change::Delete { group: group.into(), id: id.into(), uid: None, seen: Seen::Any });
    }
    /// 画面にある版が seen（[`ItemView`] の ver）のままなら書く。None なら、件がないときだけ書く。
    /// 1つでも違えば、[`Cloud::write`] で頼んだものは1つも書かず、`Changed` で断る。
    /// 比べるのは、この端末に届いている版。まだ届いていない版があれば、put や remove と同じ決まりになる
    pub fn put_if(&mut self, group: &str, id: &str, data: &str, files: &[String], seen: Option<&str>) -> String {
        self.push(group, id, data, files, Seen::Only(seen.map(str::to_owned)))
    }
    /// 画面にある版が seen のままなら消す
    pub fn remove_if(&mut self, group: &str, id: &str, seen: &str) {
        let seen = Seen::Only(Some(seen.into()));
        self.changes.push(Change::Delete { group: group.into(), id: id.into(), uid: None, seen });
    }
    /// [`Writer::remove_if`] と同じで、変更の番号を uid にする。届くと、消した印の ver がこの番号になる。
    /// 番号は毎回新しく作る。形が違うか、送信待ちにあれば、[`Cloud::write`] が `Invalid` で断る
    pub fn remove_if_as(&mut self, group: &str, id: &str, seen: &str, uid: &str) {
        let (uid, seen) = (Some(uid.into()), Seen::Only(Some(seen.into())));
        self.changes.push(Change::Delete { group: group.into(), id: id.into(), uid, seen });
    }
    fn push(&mut self, group: &str, id: &str, data: &str, files: &[String], seen: Seen) -> String {
        let ver = (self.new_id)();
        let (group, id, data) = (group.into(), id.into(), data.into());
        self.changes.push(Change::Put { group, id, data, approved: None, files: files.to_vec(), ver: Some(ver.clone()), seen });
        ver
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
    pub(crate) net: Rc<dyn Net>,
    pub(crate) outside: Rc<dyn Outside>,
    pub(crate) options: Options,
    pub(crate) files: Files,
    me: RefCell<Option<Account>>,
    rebuilt: Cell<bool>,
    listener: RefCell<Option<Listener>>,
    syncing: Once<Outcome>,
    again: Cell<bool>,
    /// [`Cloud::run`] に、次の間隔を待たずに同期してもらう
    wake: Notify,
}

impl Cloud {
    pub async fn open(store: Rc<Store>, net: Rc<dyn Net>, outside: Rc<dyn Outside>, options: Options) -> Result<Cloud> {
        let me = store.read(|tx| tx.account())?;
        let files = Files::new(&*outside);
        let cloud = Cloud {
            store,
            net,
            outside,
            options,
            files,
            me: RefCell::new(me),
            rebuilt: Cell::new(false),
            listener: RefCell::new(None),
            syncing: Once::default(),
            again: Cell::new(false),
            wake: Notify::new(),
        };
        // できなくても、次に開いたときに片づける
        let _ = cloud.tidy().await;
        Ok(cloud)
    }

    // ---- 登録 ----

    pub(crate) fn me_now(&self) -> Result<Account> {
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
        // 印は外に出ないので、呼び出し元の乱数は使わない。TypeScript 版と、乱数の使い方をそろえる
        let mut mark = [0; 16];
        entropy(&mut mark);
        let (forgot, saving) = self.store.erase(&hex(&mark))?;
        *self.me.borrow_mut() = None;
        // ファイルの中身が消えなければ、次の機会に、また消す。前に消せなかったことは、いまの答えに入れない
        let staged = away(&*self.outside, self.store.staging.clear()).await;
        // もう終わっているほかの Cloud の写しも消す
        let swept = away(&*self.outside, self.store.staging.sweep()).await;
        let cleared = self.forget_folder(saving).await;
        self.dropped().set(true);
        self.clean_up().await;
        self.changed();
        // 全部消したあとの片づけの失敗は、全体の失敗にせず、残ったと答える
        let left = staged?.is_err() || !matches!(swept, Ok(Ok(()))) || !matches!(cleared, Ok(true)) || self.dropped().get();
        Ok(if left { Forgot::Partly } else { forgot })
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

    /// まとまりがいまの共有の状態になった順を比べる番号（サーバーの通し番号）。小さいほうが先。共有を切り替え直すと、後ろに付け直される。
    /// この端末がまだサーバーから受け取っていないまとまりは None
    pub fn group_seq(&self, group: &str) -> Result<Option<i64>> {
        self.store.read(|tx| tx.get("SELECT seq FROM groups WHERE k = ? AND ready = 1", [group], |r| r.get(0)))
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
                    "SELECT i.id, c.data, i.ver, i.stamp FROM items i JOIN contents c USING (n) WHERE i.group_id = ?1 AND i.deleted = 0 AND ({last}) IS NULL ORDER BY i.id"
                ),
                [group],
                |r| {
                    let id: String = r.get(0)?;
                    let files = stored_files(tx, group, &id)?;
                    each(ItemView { id, data: r.get(1)?, ver: r.get(2)?, updated_at: r.get(3)?, pending: false, files });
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
                each(pending_item(tx, group, k)?);
            }
            Ok(())
        })
    }
    /// ファイルの大きさとハッシュ。この端末のファイルか、どれかの件の版に、両方があるときだけ
    pub fn file_info(&self, group: &str, id: &str) -> Result<Option<(i64, String)>> {
        let sql = "SELECT size, hash FROM files WHERE group_id = ?1 AND id = ?2 AND hash IS NOT NULL
                   UNION ALL SELECT size, hash FROM refs WHERE group_id = ?1 AND id = ?2 LIMIT 1";
        self.store.read(|tx| tx.get(sql, [group, id], |r| Ok((r.get(0)?, r.get(1)?))))
    }

    /// 1つの件。ないときは、消されたのか、分からないのかを分けて返す。分からないものを、消えたとみなさないこと
    pub fn item(&self, group: &str, id: &str) -> Result<Presence> {
        let person = self.person().unwrap_or_default();
        self.store.read(|tx| {
            let token = tx.text("token")?;
            let whole = token.is_some() && token == tx.text("seen")?;
            if view(tx, &person, group)?.is_none() {
                let there = tx.get("SELECT 1 FROM groups WHERE k = ?", [group], |_| Ok(()))?.is_some();
                return Ok(Presence::Unknown(if whole && !there { Unknown::Hidden } else { Unknown::Receiving }));
            }
            let last = "SELECT k, kind = 'put' FROM outbox WHERE group_id = ? AND id = ? ORDER BY k DESC LIMIT 1";
            match tx.get(last, [group, id], |r| Ok((r.get(0)?, r.get(1)?)))? {
                Some((k, true)) => return Ok(Presence::Here(pending_item(tx, group, k)?)),
                Some((_, false)) => return Ok(Presence::Removed { pending: true }),
                None => {}
            }
            let sql =
                "SELECT i.deleted, c.data, i.ver, i.stamp FROM items i LEFT JOIN contents c USING (n) WHERE i.group_id = ? AND i.id = ?";
            let stored = tx.get(sql, [group, id], |r| Ok(if r.get(0)? { None } else { Some((r.get(1)?, r.get(2)?, r.get(3)?)) }))?;
            Ok(match stored {
                Some(Some((data, ver, updated_at))) => {
                    let files = stored_files(tx, group, id)?;
                    Presence::Here(ItemView { id: id.into(), data, ver, updated_at, pending: false, files })
                }
                Some(None) => Presence::Removed { pending: false },
                None => Presence::Unknown(if whole { Unknown::Missing } else { Unknown::Receiving }),
            })
        })
    }
    /// まとまりの中の、件の版と、消した印（版が None）を、1つずつ渡す。中身は読まない。each の中から、この [`Cloud`] を呼ばないこと。
    /// ここに出ないものは、[`Cloud::item`] では Unknown になる。
    ///
    /// true は、まとまりが見えていて、受け取りも終わっている。false なら、何も渡さないか、一部しか渡していないことがあるので、
    /// ここに出なかったものを、消えたとみなさないこと
    pub fn each_state(&self, group: &str, mut each: impl FnMut(&str, Option<&str>)) -> Result<bool> {
        let person = self.person().unwrap_or_default();
        self.store.read(|tx| {
            let token = tx.text("token")?;
            let whole = token.is_some() && token == tx.text("seen")?;
            if view(tx, &person, group)?.is_none() {
                return Ok(false);
            }
            // max(k) と一緒に選んだ列は、その行のものになる（SQLite の決まり）
            tx.each(
                "SELECT id, iif(deleted, NULL, ver) FROM items i WHERE group_id = ?1
                   AND NOT EXISTS (SELECT 1 FROM outbox o WHERE o.group_id = ?1 AND o.id = i.id)
                 UNION ALL SELECT id, iif(kind = 'put', uid, NULL) FROM (SELECT id, kind, uid, max(k) FROM outbox
                   WHERE group_id = ?1 AND id IS NOT NULL GROUP BY id)",
                [group],
                |r| {
                    let (id, ver): (String, Option<String>) = (r.get(0)?, r.get(1)?);
                    each(&id, ver.as_deref());
                    Ok(true)
                },
            )?;
            Ok(whole)
        })
    }

    /// まとまりの中の消した印を、件の ID、印の番号（ver）、消された版の番号（was）で、1つずつ渡す。
    /// まだ送れていない削除も含む。was は、分からなければ None。中身は読まない。each の中から、この [`Cloud`] を呼ばないこと。
    ///
    /// 返り値は [`Cloud::each_state`] と同じ
    pub fn each_removed(&self, group: &str, mut each: impl FnMut(&str, &str, Option<&str>)) -> Result<bool> {
        let person = self.person().unwrap_or_default();
        self.store.read(|tx| {
            let token = tx.text("token")?;
            let whole = token.is_some() && token == tx.text("seen")?;
            if view(tx, &person, group)?.is_none() {
                return Ok(false);
            }
            tx.each(
                "SELECT id, ver, was FROM items i WHERE group_id = ?1 AND deleted = 1
                   AND NOT EXISTS (SELECT 1 FROM outbox o WHERE o.group_id = ?1 AND o.id = i.id)",
                [group],
                |r| {
                    each(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?.as_deref());
                    Ok(true)
                },
            )?;
            // 件ごとに、最後の書き込みより後の、はじめの削除。続けて消した分は、サーバーでは何もしない
            let put = "SELECT max(k) FROM outbox p WHERE p.group_id = ?1 AND p.id = o.id AND p.kind = 'put'";
            let first = format!("SELECT min(k) FROM outbox d WHERE d.group_id = ?1 AND d.id = o.id AND d.k > coalesce(({put}), 0)");
            tx.each(
                &format!(
                    "SELECT o.id, o.uid, o.base_ver, ({put}) IS NOT NULL, i.deleted, i.ver, i.was FROM outbox o
                     LEFT JOIN items i ON i.group_id = ?1 AND i.id = o.id WHERE o.group_id = ?1 AND o.id IS NOT NULL AND o.k = ({first})"
                ),
                [group],
                |r| {
                    let (id, uid, base_ver): (String, String, Option<String>) = (r.get(0)?, r.get(1)?, r.get(2)?);
                    let (wrote, deleted): (bool, Option<bool>) = (r.get(3)?, r.get(4)?);
                    let (ver, was): (Option<String>, Option<String>) = (r.get(5)?, r.get(6)?);
                    match (wrote, deleted, ver) {
                        // もう印がある件を消しても、サーバーの印は変わらない
                        (false, Some(true), Some(ver)) => each(&id, &ver, was.as_deref()),
                        // 消した版が決まるのは、手元の版が、消すときに見ていた版のままのときだけ
                        (false, Some(false), ver) => each(&id, &uid, ver.filter(|v| base_ver.as_ref() == Some(v)).as_deref()),
                        _ => each(&id, &uid, None),
                    }
                    Ok(true)
                },
            )?;
            Ok(whole)
        })
    }

    /// まだ送れていない変更の数
    pub fn pending_count(&self) -> Result<i64> {
        self.store.read(|tx| Ok(tx.get("SELECT count(*) FROM outbox", [], |r| r.get(0))?.unwrap_or(0)))
    }

    /// 手元の記録がためた控えを捨てる。メモリのためだけで、することは何も変わらない
    pub fn release_memory(&self) {
        self.store.release_memory();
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
    pub async fn write<T>(&self, fill: impl FnOnce(&mut Writer<'_>) -> T) -> std::result::Result<T, WriteError> {
        let me = self.me_now()?;
        let new_id = || new_id(&*self.outside);
        let mut writer = Writer { person: &me.person, new_id: &new_id, changes: Vec::new() };
        let out = fill(&mut writer);
        let changes = writer.changes;
        self.commit(&me, None, |_| Ok(changes)).await?;
        Ok(out)
    }
    /// make は、書くものを、書くのと同じトランザクションの中で作る。used は、この書き込みで用が済む「送れなかった分」
    async fn commit(
        &self,
        me: &Account,
        used: Option<&str>,
        make: impl FnOnce(&Tx<'_>) -> Result<Vec<Change>>,
    ) -> std::result::Result<(), WriteError> {
        let mut changed = Vec::new();
        let wrote = self.store.tx(|tx| {
            // 同じ人が別の Cloud で登録し直しただけなら、続けて書ける
            if tx.account()?.is_none_or(|now| now.person != me.person) {
                return Err(Code::Unregistered.into());
            }
            let changes = make(tx)?;
            let new_id = || new_id(&*self.outside);
            let queue = Queue { tx, person: &me.person, at: self.outside.now(), merge_ms: self.options.merge_ms, new_id: &new_id };
            queue.add(&changes).map_err(|e| {
                changed = e.changed;
                Error(e.code)
            })?;
            if let Some(used) = used {
                files::release(tx, used, false, self.outside.now(), self.dropped())?;
            }
            Ok(())
        });
        wrote.map_err(|e| WriteError { code: e.0, changed })?;
        self.changed();
        self.clean_up().await;
        self.wake();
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
        self.commit_approved(h.group, h.id, h.data, scope, h.files, Some(key)).await
    }
    /// 新しい「自分だけ」のまとまりに入れ直す。新しいまとまりの ID を返す。ファイルを使うものは、[`Cloud::save_held_as_new_with`]
    pub async fn save_held_as_new(&self, key: &str) -> Result<String> {
        self.save_as_new(key, None::<fn(&str, &[NewFile]) -> String>).await
    }
    /// ファイルも、新しい ID で入れ直す。fix には、中身と、ファイルの新しい ID を渡すので、中に ID があれば書き直して返す。
    /// 端末に中身がないファイルは、新しい ID がなく、入らない
    pub async fn save_held_as_new_with(&self, key: &str, fix: impl FnOnce(&str, &[NewFile]) -> String) -> Result<String> {
        self.save_as_new(key, Some(fix)).await
    }
    async fn save_as_new(&self, key: &str, fix: Option<impl FnOnce(&str, &[NewFile]) -> String>) -> Result<String> {
        let me = self.me_now()?;
        let group = format!("{}.{}", me.person, new_id(&*self.outside));
        // ファイルの記録と件を1つのトランザクションで書く。間に同期の返事が入ると、まだどこにもないまとまりのものに見える
        let make = |tx: &Tx<'_>| {
            let h = held(tx, key)?.ok_or(Code::NotFound)?;
            if !h.files.is_empty() && fix.is_none() {
                return Err(Code::Invalid.into());
            }
            let mut files = Vec::new();
            for old in h.files {
                let there = "FROM files WHERE group_id = ? AND id = ? AND state IN ('here', 'unsent')";
                let new = tx.get(&format!("SELECT 1 {there}"), [&h.group, &old], |_| Ok(()))?.map(|()| new_id(&*self.outside));
                if let Some(new) = &new {
                    // 中身は写さず、同じものを指す
                    tx.run(
                        &format!(
                            "INSERT INTO files SELECT ?, ?, size, hash, 'unsent', body, 1, ?, 0, 0, 0, 0, NULL, 0, 0, NULL, 0, NULL {there}"
                        ),
                        params![group, new, self.outside.now(), h.group, old],
                    )?;
                }
                files.push(NewFile { old, new });
            }
            let data = fix.map_or(h.data.clone(), |fix| fix(&h.data, &files));
            let files = files.into_iter().filter_map(|f| f.new).collect();
            Ok(vec![
                Change::Group { group: group.clone(), service: h.service },
                Change::Put { group: group.clone(), id: h.id, data, approved: None, files, ver: None, seen: Seen::Any },
            ])
        };
        self.commit(&me, Some(key), make).await?;
        Ok(group)
    }
    pub async fn discard_held(&self, key: &str) -> Result<()> {
        self.store.tx(|tx| files::release(tx, key, true, self.outside.now(), self.dropped()))?;
        self.clean_up().await;
        self.changed();
        Ok(())
    }
    async fn commit_approved(
        &self,
        group: String,
        id: String,
        data: String,
        scope: Scope,
        files: Vec<String>,
        used: Option<&str>,
    ) -> Result<()> {
        let me = self.me_now()?;
        self.commit(&me, used, |tx| {
            if view(tx, &me.person, &group)?.ok_or(Code::NotFound)?.scope != scope {
                return Err(Code::Scope.into());
            }
            Ok(vec![Change::Put { group, id, data, approved: Some(scope), files, ver: None, seen: Seen::Any }])
        })
        .await
        .map_err(Error::from)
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
        self.commit_approved(version.group.clone(), version.id.clone(), version.data.clone(), scope, files, None).await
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
        // JSON でないのは、途中の機械が代わりに答えたとき。サーバーには届いていない
        let body = Raw::parse(&reply.body).ok_or(Code::Offline)?;
        if !body.is_object() && !body.is_array() {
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
    pub(crate) async fn ask(&self, path: &str, body: String) -> Result<String> {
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
        let work = async || self.sync_all().await.map_or_else(Outcome::from, |()| Outcome::Ok);
        self.syncing.run(|| self.again.set(true), work).await
    }
    /// すぐに一度、そのあと every ミリ秒ごとと、書いたときに同期する。ファイルは、その横で送る。
    /// 終わらないので、やめるときは、待つのをやめる
    pub async fn run(&self, every: u64) -> Infallible {
        let synced = Notify::new();
        let sync = async {
            loop {
                if self.sync().await == Outcome::Ok {
                    synced.notify_one();
                }
                first(self.outside.sleep(every), self.wake.notified()).await;
            }
        };
        let send = async {
            loop {
                synced.notified().await;
                // 同期し終えたところなので、送るファイルがなければ、もう同期しない。送れないものが残っていても、休みなく繰り返さない
                self.send_after(true).await;
            }
        };
        match first(sync, send).await {
            First::A(never) | First::B(never) => never,
        }
    }
    /// [`Cloud::run`] に、すぐ同期してもらう。つながったときや、画面に戻ったときに呼ぶ
    pub fn wake(&self) {
        self.wake.notify_one();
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
        let received = self.write_as(&me.key, |tx| {
            Receiver { tx, person: &me.person, now: self.outside.now(), dropped: self.dropped() }.page(token.as_deref(), &res)
        })?;
        self.clean_up().await;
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

/// 送信待ちの変更が使うファイル。大きさは、端末にあるか、前の版と同じものなら分かる
fn stored_files(tx: &Tx<'_>, group: &str, item: &str) -> Result<Vec<ItemFile>> {
    let files = refs(tx, group, item)?.into_iter();
    Ok(files.map(|FileRef { id, size, hash, missing }| ItemFile { id, size: Some(size), hash: Some(hash), missing }).collect())
}
/// まだ送れていない書き込み
fn pending_item(tx: &Tx<'_>, group: &str, k: i64) -> Result<ItemView> {
    let read = |r: &Row<'_>| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
    let (id, data, ver, updated_at) = tx.get("SELECT id, data, uid, at FROM outbox WHERE k = ?", [k], read)?.ok_or(Code::Local)?;
    let files = pending_files(tx, group, &id, k)?;
    Ok(ItemView { id, data, ver, updated_at, pending: true, files })
}
fn pending_files(tx: &Tx<'_>, group: &str, item: &str, k: i64) -> Result<Vec<ItemFile>> {
    tx.all(
        "SELECT u.id, coalesce(f.size, r.size), coalesce(f.hash, r.hash), f.size IS NULL AND coalesce(r.missing, 0) FROM outbox_files u
         LEFT JOIN files f ON f.group_id = ?1 AND f.id = u.id
         LEFT JOIN refs r ON r.group_id = ?1 AND r.item = ?2 AND r.id = u.id WHERE u.k = ?3 GROUP BY u.pos ORDER BY u.pos",
        params![group, item, k],
        |r| Ok(ItemFile { id: r.get(0)?, size: r.get(1)?, hash: r.get(2)?, missing: r.get(3)? }),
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
/// 送信待ちの先頭から、件数と量の上限まで。ファイルを送り終えていない件は後にし、ほかの件は先に送る。
/// 同じ件の変更の順番は変えない。「家族にする」は、そのまとまりの変更が全部出てから送る
fn batch(tx: &Tx<'_>) -> Result<Batch> {
    let mut out = Batch { ops: "[".into(), ..Batch::default() };
    let unsent = "(f.state = 'adding' OR (f.state = 'unsent' AND f.denied = 0))";
    let any = tx.get(&format!("SELECT 1 FROM files f WHERE {unsent} LIMIT 1"), [], |_| Ok(()))?.is_some();
    // CROSS JOIN は、件が使うファイルから先に探させるため
    let blocked = format!("SELECT 1 FROM outbox_files u CROSS JOIN files f ON f.group_id = ? AND f.id = u.id WHERE u.k = ? AND {unsent}");
    // 後にする件と、そのまとまり（件は空）
    let mut later: HashSet<(String, Option<String>)> = HashSet::new();
    tx.each(
        "SELECT k, uid, kind, service, group_id, at, id, data, scope, base, base_ver, seen, cancels FROM outbox ORDER BY k",
        [],
        |r| {
            let (k, uid, kind, group): (i64, String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(4)?);
            let text = |n: usize| Ok::<_, Error>(r.get_ref(n)?.as_str_or_null().map_err(|_| Code::Local)?);
            if any && kind != "group" {
                let at = (group.clone(), text(6)?.map(String::from));
                let wait = match kind.as_str() {
                    "share" => text(8)? == Some(Scope::Family.as_str()) && later.contains(&at),
                    _ => later.contains(&at) || tx.get(&blocked, params![group, k], |_| Ok(()))?.is_some(),
                };
                if wait {
                    later.insert(at);
                    later.insert((group, None));
                    return Ok(true);
                }
            }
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

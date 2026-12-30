//! ファイルの中身を、端末に置く、送る、受け取る。どの変更と一緒に送るかは [`crate::cloud`] が決める

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::io::Read;
use std::rc::{Rc, Weak};

use rusqlite::{Row, params};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, Semaphore};

use crate::bodies::{Body, CHUNK, Writing, root};
use crate::cloud::{Cloud, Outcome};
use crate::enqueue::view;
use crate::error::{Code, Result};
use crate::json::Raw;
use crate::once::{First, Once, first};
use crate::outside::{Outside, PartInfo, Received, Wanted, away, chance, hex, new_id};
use crate::store::Tx;
use crate::wire::{Account, Fields, FileRef, Json, Usage};

/// 同じ記録を使う別の [`Cloud`] が送っていれば、任せる。それが終わっていたら、この時間のあとに引き継ぐ
const LEASE_MS: i64 = 15_000;
/// 使う変更がないまま、送らずに残っているファイルを捨てるまで
const UNUSED_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const RETRIES: usize = 5;
/// 同時に受け取る数。サーバーが1台の端末のために持つ量には上限がある
const RECEIVING: usize = 6;
/// 混んでいると断られたときに、やり直すまで。毎回2倍にする
const BUSY_MS: f64 = 500.0;

/// 送信待ちの変更が使っている。files の行について見る。
/// CROSS JOIN は、ID から先に探させるため。SQLite に任せると、ファイル1つごとに、まとまりの変更を全部見る
const WAITING: &str =
    "EXISTS (SELECT 1 FROM outbox_files u CROSS JOIN outbox o ON o.k = u.k WHERE u.id = files.id AND o.group_id = files.group_id)";
/// 送信待ちの変更か「送れなかった分」が使っている。端末から捨てない
const IN_USE: &str =
    "(EXISTS (SELECT 1 FROM outbox_files u CROSS JOIN outbox o ON o.k = u.k WHERE u.id = files.id AND o.group_id = files.group_id)
  OR EXISTS (SELECT 1 FROM held_files u CROSS JOIN held h ON h.k = u.k WHERE u.id = files.id AND h.group_id = files.group_id))";
/// 自分が足して、サーバーに預けたと分かっていないもの。中身はこの端末にしかないので、まとまりが見えなくなっても残す
const ONLY_HERE: &str = "(added = 1 AND (state = 'adding' OR (state = 'unsent' AND resend = 0)))";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    /// 送る順番か、つながるのを待っている
    Waiting,
    Sending,
    Receiving,
    /// 端末にもサーバーにもある
    Here,
}
pub struct FileView {
    pub group: String,
    pub id: String,
    pub size: i64,
    /// サーバーに届いた量。`Receiving` なら、端末に届いた量
    pub done: i64,
    pub state: FileState,
    /// `Full` なら、サーバーに置く場所がない。空けば送る。`Changed` なら、足したあとで中身が書き換えられていて、もう送らない
    pub error: Option<Code>,
}
/// 受け取っている量と、全部の量
pub type Progress = Rc<dyn Fn(u64, u64)>;

type Watcher = Weak<dyn Fn(u64, u64)>;
/// まとまりと、ファイルの ID
type Key = (String, String);

struct Active {
    at: Key,
    /// いまの部分のうち、送れた量
    bytes: Cell<u64>,
    stop: Cell<bool>,
    stopped: Notify,
}
#[derive(Default)]
struct Getting {
    once: Once<Result<Body>>,
    done: Cell<u64>,
    watchers: RefCell<Vec<Watcher>>,
}

pub(crate) struct Files {
    /// この [`Cloud`] の目印
    by: i64,
    sending: Once<Result<bool>>,
    /// いま送っているファイル
    active: RefCell<Option<Rc<Active>>>,
    /// 受け取り始められる残りの数
    pub slots: Semaphore,
    receiving: RefCell<HashMap<Key, Rc<Getting>>>,
    /// 消したファイルの中身が、まだ置き場にある
    dropped: Cell<bool>,
}
impl Files {
    pub fn new(outside: &dyn Outside) -> Files {
        Files {
            by: (chance(outside) * 4_294_967_296.0) as i64,
            sending: Once::default(),
            active: RefCell::new(None),
            slots: Semaphore::new(RECEIVING),
            receiving: RefCell::new(HashMap::new()),
            dropped: Cell::new(false),
        }
    }
}

struct Stored {
    group: String,
    id: String,
    size: u64,
    hash: Option<String>,
    body: String,
    resend: bool,
    ask: bool,
    lost: Option<String>,
}
const STORED: &str = "group_id, id, size, hash, body, resend, ask, lost";
fn stored(r: &Row<'_>) -> rusqlite::Result<Stored> {
    Ok(Stored {
        group: r.get(0)?,
        id: r.get(1)?,
        size: r.get::<_, i64>(2)?.unsigned_abs(),
        hash: r.get(3)?,
        body: r.get(4)?,
        resend: r.get(5)?,
        ask: r.get(6)?,
        lost: r.get(7)?,
    })
}
/// 送っている間に、巻き戻りに気づいていない行。気づいていたら、前のサーバーの返事かもしれないので、使わずに、もう一度尋ねる
const SAME: &str = "group_id = ?1 AND id = ?2 AND resend = ?3 AND lost IS ?4";

fn status_error(status: u16) -> Code {
    match status {
        401 => Code::Unregistered,
        404 => Code::NoFile,
        507 => Code::Full,
        _ => Code::Server,
    }
}
// ---- 同期の中で、ファイルの記録を直す ----

/// まとまりが見える。オフラインで作ったまとまりは、送り終えるまで groups にない
const VISIBLE: &str =
    "(EXISTS (SELECT 1 FROM groups g WHERE g.k = files.group_id) OR EXISTS (SELECT 1 FROM outbox o WHERE o.group_id = files.group_id))";

/// give_file で渡されて、まだサーバーが預かっていないもの。まとまりが見えなくなった時を覚え、また見えたら忘れる
fn mark_unseen(tx: &Tx<'_>, now: i64) -> Result<()> {
    tx.run(&format!("UPDATE files SET unseen = ? WHERE given = 1 AND unseen IS NULL AND NOT {VISIBLE}"), [now])?;
    tx.run(&format!("UPDATE files SET unseen = NULL WHERE unseen IS NOT NULL AND {VISIBLE}"), []).map(drop)
}

/// 使う変更がなくなった、まだ送っていないファイル。すぐには消さず、ここから数えて 7 日残す。付け直すことがあるため。
/// ids は、ファイルの ID を選ぶ SQL
fn unlinked(tx: &Tx<'_>, group: &str, ids: &str, k: impl rusqlite::ToSql, now: i64) -> Result<()> {
    let sql = format!("UPDATE files SET at = ?1 WHERE state = 'unsent' AND group_id = ?2 AND id IN ({ids})");
    tx.run(&sql, params![now, group, k]).map(drop)
}
/// 送信待ちの変更を取り消す前に
pub(crate) fn unlink_op(tx: &Tx<'_>, group: &str, k: i64, now: i64) -> Result<()> {
    unlinked(tx, group, "SELECT id FROM outbox_files WHERE k = ?3", k, now)
}
/// 送る対象から外れたファイルの「置き場がいっぱい」の印を消す。残すと、あとで対象に戻ったときに、
/// 送り直す前から [`Cloud::any_full`] が真になる。送信待ちの変更を取り消したあとに呼ぶ
pub(crate) fn unmark_full(tx: &Tx<'_>, group: &str) -> Result<()> {
    let sql = format!("UPDATE files SET error = NULL WHERE group_id = ? AND error = 'full' AND resend = 0 AND NOT {WAITING}");
    tx.run(&sql, [group]).map(drop)
}
/// もう見えないファイルを、端末から消す。which は、どの行か
fn drop_files(tx: &Tx<'_>, which: &str, args: &[&str], dropped: &Cell<bool>) -> Result<()> {
    // give_file が足している途中のものは、消さない。まとまりが見えなくなったら、give_file が元の場所に戻す
    // give_file で渡されたものは、サーバーが預かるまで、この端末にしかない。長く見えないときに tidy が消すだけ
    let which = format!("gone = 0 AND NOT (added = 0 AND state = 'adding') AND NOT (given = 1 AND state = 'unsent') AND {which}");
    let args = || rusqlite::params_from_iter(args);
    // 控えから戻したあとは、中身を持つのがこの端末だけかもしれない。送り終えてから消す
    tx.run(&format!("UPDATE files SET state = 'unsent', resend = 1, gone = 1, checking = 0 WHERE lost IS NOT NULL AND {which}"), args())?;
    if tx.run(&format!("DELETE FROM files WHERE lost IS NULL AND {which}"), args())? > 0 {
        dropped.set(true);
    }
    Ok(())
}
/// まとまりが見えなくなった。まだ送っていない、自分が足したものだけは残す
pub(crate) fn group_gone(tx: &Tx<'_>, group: &str, now: i64, dropped: &Cell<bool>) -> Result<()> {
    mark_unseen(tx, now)?;
    drop_files(tx, &format!("group_id = ? AND NOT {ONLY_HERE} AND NOT (added = 1 AND {IN_USE})"), &[group], dropped)
}
/// まとまりを受け取り直す。受け取り終えてから、まだ使われているかを見る
pub(crate) fn group_again(tx: &Tx<'_>, group: &str) -> Result<()> {
    tx.run("UPDATE files SET checking = 1 WHERE group_id = ? AND gone = 0", [group]).map(drop)
}
/// 受け取り終えたあと、見えなくなったまとまりのものと、受け取り直したまとまりでもう使われていないものを、端末から消す
pub(crate) fn check(tx: &Tx<'_>, now: i64, dropped: &Cell<bool>) -> Result<()> {
    mark_unseen(tx, now)?;
    let keep = format!(
        "({VISIBLE} AND (checking = 0 OR EXISTS (SELECT 1 FROM refs r WHERE r.group_id = files.group_id AND r.id = files.id AND r.hash = files.hash)))"
    );
    drop_files(tx, &format!("NOT {keep} AND NOT {ONLY_HERE} AND NOT (added = 1 AND {IN_USE})"), &[], dropped)?;
    tx.run("UPDATE files SET checking = 0 WHERE checking = 1 AND gone = 0", [])?;
    tx.run("UPDATE files SET denied = 0 WHERE denied = 1 AND gone = 0 AND EXISTS (SELECT 1 FROM groups g WHERE g.k = files.group_id)", [])
        .map(drop)
}
/// 巻き戻りで、サーバーから中身が失われていた。この端末にあれば送り直す
pub(crate) fn missing(tx: &Tx<'_>, group: &str, f: &FileRef) -> Result<()> {
    tx.run(
        "UPDATE files SET state = 'unsent', resend = 1, denied = 0 WHERE group_id = ? AND id = ? AND hash = ? AND state IN ('here', 'unsent')",
        [group, &f.id, &f.hash],
    )
    .map(drop)
}
/// ファイルがサーバーにないと断られた。端末に中身があれば、もう一度送ってから書く。なければ false
pub(crate) fn send_first(tx: &Tx<'_>, group: &str, k: i64) -> Result<bool> {
    if tx.get("SELECT misses FROM outbox WHERE k = ?", [k], |r| r.get::<_, i64>(0))?.unwrap_or(0) >= 3 {
        return Ok(false);
    }
    let mine = "group_id = ? AND id IN (SELECT id FROM outbox_files WHERE k = ?)";
    let found = tx.get(&format!("SELECT 1 FROM files WHERE {mine} AND state IN ('here', 'unsent')"), params![group, k], |_| Ok(()))?;
    tx.run(
        &format!(
            "UPDATE files SET state = 'unsent', denied = 0, resend = resend OR state = 'here' WHERE {mine} AND (state = 'here' OR denied = 1)"
        ),
        params![group, k],
    )?;
    if found.is_some() {
        tx.run("UPDATE outbox SET misses = misses + 1 WHERE k = ?", [k])?;
    }
    Ok(found.is_some())
}
/// サーバーが古い時点に戻っていた。預けたはずの中身も、失われたかもしれない。残っているかを、1つずつ尋ねる
pub(crate) fn rewound(tx: &Tx<'_>, person: &str, from: &str) -> Result<()> {
    tx.run(
        "UPDATE files SET state = 'unsent', ask = ask OR NOT resend, resend = 1, denied = 0,
           lost = iif(substr(group_id, 1, length(?1) + 1) = ?1 || '.', NULL, ?2)
         WHERE gone = 0 AND (state = 'here' OR resend = 1)",
        [person, from],
    )
    .map(drop)
}
/// 「送れなかった分」の用が済む。まとまりがもう見えないか、本人が捨てたのなら、それだけが使っていたファイルも消す。
/// 「送れなかった分」の行も、ここで消す
pub(crate) fn release(tx: &Tx<'_>, k: &str, discarded: bool, now: i64, dropped: &Cell<bool>) -> Result<()> {
    let Some(group) = tx.get("SELECT group_id FROM held WHERE k = ?", [k], |r| r.get::<_, String>(0))? else { return Ok(()) };
    let files: Vec<String> = tx.all("SELECT id FROM held_files WHERE k = ?", [k], |r| r.get(0))?;
    tx.run("DELETE FROM held WHERE k = ?", [k])?;
    let visible = tx.get("SELECT 1 FROM groups WHERE k = ?", [&group], |_| Ok(()))?.is_some();
    for id in files {
        if !visible || discarded {
            let which = if visible { "state = 'unsent' AND resend = 0" } else { "1" };
            drop_files(tx, &format!("group_id = ? AND id = ? AND {which} AND NOT {IN_USE}"), &[&group, &id], dropped)?;
        }
        if !discarded {
            unlinked(tx, &group, "?3", &id, now)?;
        }
    }
    Ok(())
}

impl Cloud {
    // ---- 端末に置く ----

    /// ファイルを端末に置き、ID を返す。この ID を、件を書くとき（[`crate::Writer::put`] の files）に渡すと、その件と一緒に送る。
    /// オフラインでも足せて、つながったら続きから送る。中身は変えられない。直したら、新しいファイルとして足す
    pub async fn add_file(&self, group: &str, from: impl Read + Send + 'static) -> Result<String> {
        let me = self.me_now()?;
        if self.store.read(|tx| view(tx, &me.person, group))?.is_none() {
            return Err(Code::NotFound.into());
        }
        let id = new_id(&*self.outside);
        let body = new_id(&*self.outside);
        self.write_as(&me.key, |tx| {
            tx.run(
                "INSERT INTO files VALUES (?, ?, 0, NULL, 'adding', ?, 1, ?, 0, 0, 0, 0, NULL, 0, 0, NULL, 0, NULL)",
                params![group, id, body, self.outside.now()],
            )
        })?;
        let added = match self.fill(&body, Box::new(from)).await {
            Ok(size) => self.write_as(&me.key, |tx| {
                // 待つ間に、端末から全部消したかもしれない
                match tx
                    .run("UPDATE files SET state = 'unsent', size = ? WHERE group_id = ? AND id = ?", params![size as i64, group, id])?
                {
                    0 => Err(Code::Unregistered.into()),
                    _ => Ok(()),
                }
            }),
            Err(e) => Err(e),
        };
        if let Err(e) = added {
            self.store.tx(|tx| tx.run("DELETE FROM files WHERE group_id = ? AND id = ?", [group, &id]))?;
            self.collect().await?;
            return Err(e);
        }
        self.changed();
        Ok(id)
    }
    /// 中身を書き切る。大きさを返す
    async fn fill(&self, name: &str, mut from: Box<dyn Read + Send>) -> Result<u64> {
        enum Then {
            More,
            Full(Vec<u8>),
            End,
        }
        let bodies = self.store.bodies.clone();
        let limit = self.options.keep_bytes;
        let at = name.to_string();
        let mut to = away(&*self.outside, move || bodies.create(&at)).await??.ok_or(Code::Local)?;
        let mut left = Vec::new();
        loop {
            let work = move || -> std::io::Result<_> {
                let mut buf = left;
                // やめたら止まるように、切りのよい量で戻る
                for _ in 0..16 {
                    if buf.is_empty() {
                        Read::by_ref(&mut from).take(CHUNK as u64).read_to_end(&mut buf)?;
                    }
                    if buf.is_empty() {
                        to.flush(true)?;
                        return Ok((from, to, Then::End));
                    }
                    if !to.push(&buf, limit)? {
                        return Ok((from, to, Then::Full(buf)));
                    }
                    buf.clear();
                }
                Ok((from, to, Then::More))
            };
            let then;
            (from, to, then) = away(&*self.outside, work).await??;
            left = match then {
                Then::End => return Ok(to.len),
                Then::More => Vec::new(),
                Then::Full(buf) if self.evict(name, true).await? => buf,
                Then::Full(_) => return Err(Code::DeviceFull.into()),
            };
        }
    }
    /// 端末の置き場がいっぱいなので、サーバーから取り直せるものを、古い順に1つ捨てる。捨てるものがなければ false。
    /// mine: 本人が足すもののため。ほかになければ、受け取っている最中のものも捨てる。捨てても、受け取っている呼び出しには中身を渡せる
    async fn evict(&self, keep: &str, mine: bool) -> Result<bool> {
        let sql = format!(
            "SELECT group_id, id FROM files WHERE state IN ('here', 'getting') AND lost IS NULL AND body <> ? AND NOT {IN_USE}
             ORDER BY at, group_id, id"
        );
        let found = self.store.tx(|tx| {
            let (mut oldest, mut last): (Option<Key>, Option<Key>) = (None, None);
            tx.each(&sql, [keep], |r| {
                let at = (r.get(0)?, r.get(1)?);
                let busy = self.files.receiving.borrow().contains_key(&at);
                if !busy {
                    oldest = Some(at);
                } else if mine && last.is_none() {
                    last = Some(at);
                }
                Ok(busy)
            })?;
            let Some((group, id)) = oldest.or(last) else { return Ok(false) };
            tx.run("DELETE FROM files WHERE group_id = ? AND id = ?", [group, id])?;
            Ok(true)
        })?;
        // 捨てるものがなくても、記録のない中身が残っていれば、空く
        Ok(self.collect().await? || found)
    }
    /// どのファイルからも指されていない中身を消す。1つでも消したら true。消せないものは、次の機会に回す
    pub(crate) async fn collect(&self) -> Result<bool> {
        // 先に中身の一覧を取る。逆だと、間に足されたファイルの中身を消してしまう
        let bodies = self.store.bodies.clone();
        let mut names = away(&*self.outside, move || bodies.list()).await??;
        self.store.tx(|tx| {
            tx.run("DELETE FROM hashes WHERE NOT EXISTS (SELECT 1 FROM files WHERE body = hashes.body)", [])?;
            let mut used = HashSet::new();
            for name in &names {
                if tx.get("SELECT 1 FROM files WHERE body = ?", [name], |_| Ok(()))?.is_some() {
                    used.insert(name.clone());
                }
            }
            names.retain(|n| !used.contains(n));
            Ok(())
        })?;
        if names.is_empty() {
            return Ok(false);
        }
        let bodies = self.store.bodies.clone();
        let (removed, left) = away(&*self.outside, move || bodies.remove(&names)).await?;
        if left > 0 {
            self.files.dropped.set(true);
        }
        Ok(removed > 0)
    }
    /// 記録から消したファイルの中身を、置き場から消す。大きいので、記録の書き込みとは分ける。できなければ、次の機会に消す
    pub(crate) async fn clean_up(&self) {
        if !self.options.keep_files {
            let _ = self.let_go();
        }
        if self.files.dropped.take() && self.collect().await.is_err() {
            self.files.dropped.set(true);
        }
    }
    /// 端末に残さない動きのとき、サーバーから取り直せるようになったものを消す。
    /// 預けた直後に控えから戻ると、使う件が断られ、中身がもう一度要る。だから、使う件が入るまでは持っておく
    fn let_go(&self) -> Result<()> {
        let which = format!("state = 'here' AND lost IS NULL AND NOT {IN_USE}");
        if self.store.read(|tx| tx.get(&format!("SELECT 1 FROM files WHERE {which} LIMIT 1"), [], |_| Ok(())))?.is_some()
            && self.store.tx(|tx| tx.run(&format!("DELETE FROM files WHERE {which}"), []))? > 0
        {
            self.files.dropped.set(true);
        }
        Ok(())
    }
    pub(crate) fn dropped(&self) -> &Cell<bool> {
        &self.files.dropped
    }
    /// 開いたときの片づけ
    pub(crate) async fn tidy(&self) -> Result<()> {
        // 片づけられなくても、ほかの片づけはする
        let _ = away(&*self.outside, self.store.staging.sweep()).await;
        let _ = self.sweep_saving().await;
        if !self.options.keep_files {
            self.let_go()?;
        }
        let now = self.outside.now();
        let old = now - UNUSED_MS;
        self.store.tx(|tx| {
            // 先に見直すので、また見えたものは消えない
            mark_unseen(tx, now)?;
            // 「送れなかった分」などが使う間は残す。本人が入れ直せるように
            tx.run(&format!("DELETE FROM files WHERE given = 1 AND state = 'unsent' AND unseen <= ? AND NOT {IN_USE}"), [old])?;
            tx.run(
                &format!("DELETE FROM files WHERE (state = 'adding' OR (state = 'unsent' AND resend = 0)) AND at <= ? AND NOT {IN_USE}"),
                [old],
            )
        })?;
        self.collect().await.map(drop)
    }
    async fn body(&self, name: &str, size: u64) -> Result<Option<Body>> {
        let (bodies, name) = (self.store.bodies.clone(), name.to_string());
        Ok(away(&*self.outside, move || bodies.read(&name, size)).await??)
    }

    // ---- 見せる ----

    /// このファイルは、まだ送っていないか。送り直すものは含めない
    pub fn unsent_file(&self, group: &str, id: &str) -> Result<bool> {
        let sql = "SELECT 1 FROM files WHERE group_id = ? AND id = ? AND state = 'unsent' AND resend = 0";
        Ok(self.store.read(|tx| tx.get(sql, [group, id], |_| Ok(())))?.is_some())
    }

    /// サーバーに置く場所がなくて、まだ送れていないファイルがあるか。数えも並べもしない。
    /// 送らないもの（使う変更がなくなった、まとまりが見えないと断られた）に残った印は、数えない
    pub fn any_full(&self) -> Result<bool> {
        let sql =
            format!("SELECT 1 FROM files WHERE state = 'unsent' AND error = 'full' AND denied = 0 AND (resend = 1 OR {WAITING}) LIMIT 1");
        Ok(self.store.read(|tx| tx.get(&sql, [], |_| Ok(())))?.is_some())
    }

    /// 送っているもの、受け取っているもの、端末にあるもの
    pub fn files(&self, group: Option<&str>) -> Result<Vec<FileView>> {
        let active = self.files.active.borrow().clone();
        let receiving = self.files.receiving.borrow();
        let mut out = Vec::new();
        self.store.read(|tx| {
            tx.each(
                "SELECT group_id, id, size, sent, state, ask, error FROM files
                 WHERE gone = 0 AND state <> 'adding' AND (?1 IS NULL OR group_id = ?1) ORDER BY group_id, id",
                [group],
                |r| {
                    let at: Key = (r.get(0)?, r.get(1)?);
                    let (size, sent, state, ask): (i64, i64, String, bool) = (r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?);
                    let error = match r.get::<_, Option<String>>(6)?.as_deref() {
                        Some("full") => Some(Code::Full),
                        Some("changed") => Some(Code::Changed),
                        Some(_) => Some(Code::Server),
                        None => None,
                    };
                    let getting = receiving.get(&at);
                    let sending = active.as_ref().filter(|a| a.at == at);
                    let (state, done) = match getting {
                        Some(g) => (FileState::Receiving, g.done.get() as i64),
                        None if state == "getting" => return Ok(true),
                        None => {
                            let done = size.min(sent + sending.map_or(0, |a| a.bytes.get() as i64));
                            let state = match sending {
                                _ if state == "here" || ask => FileState::Here,
                                Some(_) => FileState::Sending,
                                None => FileState::Waiting,
                            };
                            (state, done)
                        }
                    };
                    let (group, id) = at;
                    out.push(FileView { group, id, size, done, state, error });
                    Ok(true)
                },
            )
        })?;
        Ok(out)
    }
    /// ファイルを置く場所の、使っている量と上限（全員の合計）
    pub async fn file_usage(&self) -> Result<Usage> {
        Usage::parse(&self.ask("/v1/files/usage", "{}".into()).await?)
    }

    // ---- 送る ----

    /// 送れるファイルを送り、送信待ちの変更も送る。送るファイルがなくても、変更があれば同期する。
    /// 前に、ファイルを送り終えて、使う件を送る前に止まっていることがあるため
    pub async fn send_files(&self) -> Outcome {
        self.send_after(false).await
    }
    /// [`Cloud::send_files`] の1回り分。送れるものを全部送ってから、1回だけ同期する。同期の間に足されたものは、次に回す。
    /// たくさん足している横で呼ぶと、同期が何件かに1回で済む。true は、1つでも送り終えた
    pub async fn send_queued(&self) -> (bool, Outcome) {
        let sent = self.files.sending.run(|| (), async || self.send_all().await).await;
        match sent.and_then(|sent| Ok((sent, sent || self.pending_count()? > 0))) {
            Ok((sent, true)) => (sent, self.sync().await),
            Ok((sent, false)) => (sent, Outcome::Ok),
            Err(e) => (false, e.into()),
        }
    }
    /// synced なら、同期し終えたところ
    pub(crate) async fn send_after(&self, mut synced: bool) -> Outcome {
        loop {
            let sent = self.files.sending.run(|| (), async || self.send_all().await).await;
            match sent.and_then(|sent| Ok(sent || (!synced && self.pending_count()? > 0))) {
                Ok(true) => {}
                Ok(false) => return Outcome::Ok,
                Err(e) => return e.into(),
            }
            let outcome = self.sync().await;
            if outcome != Outcome::Ok {
                return outcome;
            }
            synced = true;
        }
    }
    /// 送るものがなくなるまで送る。1つでも送り終えたら true
    async fn send_all(&self) -> Result<bool> {
        let key = self.me_now()?.key;
        let mut failed = HashSet::new();
        let mut last = Key::default();
        let mut sent = false;
        // 端末の中身を、いまは読めなかった
        let mut unread = None;
        let out = loop {
            let f = match self.lease(&key, &last, &failed) {
                Ok(Some(f)) => f,
                Ok(None) => break if sent { Ok(true) } else { unread.map_or(Ok(false), Err) },
                Err(e) => break Err(e),
            };
            /// どう終わっても、送っていないことにする
            struct Now<'a>(&'a Files);
            impl Drop for Now<'_> {
                fn drop(&mut self) {
                    self.0.active.borrow_mut().take();
                }
            }
            let at = (f.group.clone(), f.id.clone());
            last = at.clone();
            let active = Rc::new(Active { at: at.clone(), bytes: Cell::new(0), stop: Cell::new(false), stopped: Notify::new() });
            *self.files.active.borrow_mut() = Some(active.clone());
            let now = Now(&self.files);
            // 大きなファイルを送る間も、別の Cloud に引き継がれないようにする
            let done = match first(self.send_one(&key, &f, &active), self.beat()).await {
                First::A(done) => done,
                First::B(never) => match never {},
            };
            drop(now);
            let failure = match done {
                Ok(()) => {
                    sent = true;
                    None
                }
                Err(e) if matches!(e.0, Code::Offline | Code::Unregistered) => {
                    self.changed();
                    break Err(e);
                }
                // 記録も中身も残し、ほかのファイルを続けて、次に頼まれたときにやり直す
                Err(e) if e.0 == Code::Local => {
                    unread = Some(e);
                    failed.insert(at);
                    self.changed();
                    continue;
                }
                Err(e) => Some(match e.0 {
                    Code::Full => "full",
                    Code::Changed => "changed",
                    _ => "server",
                }),
            };
            if let Some(error) = failure {
                // 送っている間に、送る対象から外れたものには、「いっぱい」の印を付けない
                let sql =
                    format!("UPDATE files SET error = ?1 WHERE group_id = ?2 AND id = ?3 AND (?1 <> 'full' OR resend = 1 OR {WAITING})");
                let wrote = self.write_as(&key, |tx| tx.run(&sql, [error, &at.0, &at.1]));
                if let Err(e) = wrote {
                    break Err(e);
                }
                failed.insert(at);
            }
            self.changed();
        };
        let mine = format!("{{\"by\":{},%", self.files.by);
        self.store.tx(|tx| tx.run("DELETE FROM meta WHERE k = 'sending' AND v LIKE ?", [mine]))?;
        out
    }
    /// last の次に送るもの。別の [`Cloud`] が送っていれば、ない。
    /// 終わりまで来たら、間に足されたものがないかを、はじめから見る。毎回はじめから見ると、断られたものが多いときに遅い
    fn lease(&self, key: &str, last: &Key, failed: &HashSet<Key>) -> Result<Option<Stored>> {
        // 見えなくなったものは、もう捨てるだけなので、要るかを尋ねない。要る件を、ほかの端末がまだ送り直していないだけかもしれない
        let sql = format!(
            "SELECT group_id, id, size, hash, body, resend, ask AND NOT gone AND NOT {WAITING}, lost FROM files
             WHERE state = 'unsent' AND denied = 0 AND error IS NOT 'changed' AND (resend = 1 OR {WAITING})
               AND (group_id, id) > (?, ?) ORDER BY group_id, id"
        );
        let none = Key::default();
        self.write_as(key, |tx| {
            let mut next = None;
            for from in [last, &none] {
                if next.is_none() {
                    tx.each(&sql, [&from.0, &from.1], |r| {
                        let f = stored(r)?;
                        let skip = failed.contains(&(f.group.clone(), f.id.clone()));
                        if !skip {
                            next = Some(f);
                        }
                        Ok(skip)
                    })?;
                }
            }
            Ok(if next.is_some() && self.hold(tx)? { next } else { None })
        })
    }
    /// 送る役を、しばらく持つ。別の [`Cloud`] が持っていたら false
    fn hold(&self, tx: &Tx<'_>) -> Result<bool> {
        let now = self.outside.now();
        if let Some(held) = tx.meta("sending")? {
            let held = Raw::parse(&held).and_then(|v| Fields::of(Some(v)).ok());
            let (by, until) = held.map_or((0, 0), |f| (f.maybe_int("by").unwrap_or(0), f.maybe_int("until").unwrap_or(0)));
            // 時計が大きく戻っても、ずっと待ち続けない
            if by != self.files.by && until > now && until <= now + LEASE_MS {
                return Ok(false);
            }
            // 前に書いてから1秒以内なら、書き直さない。小さいファイルを続けて送るとき、1件ごとの確定を減らす
            if by == self.files.by && until >= now + LEASE_MS - 1000 && until <= now + LEASE_MS {
                return Ok(true);
            }
        }
        tx.set_meta("sending", &Json::new().int("by", self.files.by).int("until", now + LEASE_MS).end())?;
        Ok(true)
    }
    async fn beat(&self) -> Infallible {
        loop {
            self.outside.sleep(LEASE_MS as u64 / 3).await;
            let _ = self.store.tx(|tx| self.hold(tx));
        }
    }

    async fn send_one(&self, key: &str, f: &Stored, active: &Active) -> Result<()> {
        let Some(body) = self.body(&f.body, f.size).await? else {
            // 端末から中身がなくなっている。使う変更は、サーバーに断ってもらい、本人に伝わるようにする
            return self.write_as(key, |tx| tx.run("DELETE FROM files WHERE group_id = ? AND id = ?", [&f.group, &f.id]).map(drop));
        };
        let at = || Json::new().text("group", &f.group).text("id", &f.id);
        let part = self.options.part_bytes;
        let count = usize::try_from(f.size.div_ceil(part)).map_err(|_| Code::Invalid)?;
        let mut hashes: Vec<String> = self.store.read(|tx| {
            tx.all("SELECT hash FROM hashes WHERE body = ? AND n < ? ORDER BY n", params![f.body, count as i64], |r| r.get(0))
        })?;
        // ここまでは、もう記録してある
        let mut saved = hashes.len();
        let forget = |hashes: &mut Vec<String>, saved: &mut usize| {
            hashes.clear();
            *saved = 0;
            self.write_as(key, |tx| tx.run("DELETE FROM hashes WHERE body = ?", [&f.body]).map(drop))
        };

        for _ in 0..RETRIES {
            self.go_on(key, f, active).await?;
            let known = f.hash.clone().or_else(|| (hashes.len() == count).then(|| root(&hashes)));
            let ask = at().int("size", f.size as i64).maybe("hash", known.as_deref()).maybe("lost", f.lost.as_deref()).flag("ask", f.ask);
            let begun = self.call("/v1/files/begin", ask.end(), Some(key)).await?;
            match begun.status {
                200 => {}
                404 => return self.refused(key, f).await,
                422 => {
                    // 前に送りかけたものと、中身が違う。はじめから送り直す
                    forget(&mut hashes, &mut saved)?;
                    self.call("/v1/files/cancel", at().end(), Some(key)).await?;
                    continue;
                }
                status => return Err(status_error(status).into()),
            }
            let reply = Fields::parse(&begun.body)?;
            if reply.get("wanted").is_some_and(|v| !v.truthy()) {
                return self.unwanted(key, f);
            }
            if reply.flag("done") {
                return self.sent(key, f, known.as_deref()).await;
            }
            let mut there = vec![false; count];
            for range in reply.list("have")? {
                let ends = range.array(2).ok_or(Code::Server)?;
                let [from, to] = ends[..] else { return Err(Code::Server.into()) };
                let [from, to] = [from, to].map(|n| n.number().map_or(0, |n| n as usize).min(count));
                there[from.min(to)..to].fill(true);
            }
            let mut again = false;
            for n in 0..count {
                let from = n as u64 * part;
                let piece = body.slice(from, part.min(f.size - from));
                if hashes.len() == n {
                    let piece = piece.clone();
                    hashes.push(away(&*self.outside, move || piece.hash()).await??);
                }
                if there[n] {
                    continue;
                }
                active.bytes.set(0);
                let sent = |bytes| {
                    active.bytes.set(bytes);
                    self.changed();
                };
                let info = PartInfo { group: &f.group, id: &f.id, part: n, hash: &hashes[n] };
                let reply = match first(self.net.send(key, info, piece.clone(), &sent), active.stopped.notified()).await {
                    First::A(Ok(reply)) => reply,
                    First::A(Err(_)) => {
                        self.go_on(key, f, active).await?;
                        // 中身を読めなくても、通信は失敗する。端末の中だけで読み直して、つながらないのと分ける
                        away(&*self.outside, move || piece.hash()).await??;
                        return Err(Code::Offline.into());
                    }
                    First::B(()) => {
                        self.go_on(key, f, active).await?;
                        return Err(Code::Offline.into());
                    }
                };
                match reply.status {
                    200 => {
                        there[n] = true;
                        // 最後の部分は、すぐ finish して送り終わりを書くので、進み具合は書かない。画面には届いた分として見せる
                        if there.iter().all(|t| *t) {
                            active.bytes.set(part.min(f.size - from) as _);
                            self.changed();
                            continue;
                        }
                        active.bytes.set(0);
                        let sent = f.size.min(there.iter().filter(|t| **t).count() as u64 * part);
                        let kept = self.write_as(key, |tx| {
                            let sql = "UPDATE files SET sent = ?, error = NULL WHERE group_id = ? AND id = ?";
                            if tx.run(sql, params![sent as i64, f.group, f.id])? == 0 {
                                return Ok(false);
                            }
                            for (n, hash) in hashes.iter().enumerate().skip(saved) {
                                tx.run("INSERT OR REPLACE INTO hashes VALUES (?, ?, ?)", params![f.body, n as i64, hash])?;
                            }
                            self.hold(tx)?;
                            Ok(true)
                        })?;
                        if kept {
                            saved = hashes.len();
                        } else {
                            self.go_on(key, f, active).await?;
                        }
                        self.changed();
                    }
                    // 送りかけが期限で消えた、別の Cloud が同じ部分を送っている、途中で中身が壊れた
                    404 | 409 | 422 => {
                        // 自分の側の中身が、前に計算したときと違っていないか
                        let piece = body.slice(from, part.min(f.size - from));
                        if reply.status == 422 && away(&*self.outside, move || piece.hash()).await?? != hashes[n] {
                            return Err(Code::Changed.into());
                        }
                        if reply.status == 409 {
                            self.outside.sleep(500 + (chance(&*self.outside) * 1500.0) as u64).await;
                        }
                        again = true;
                        break;
                    }
                    status => return Err(status_error(status).into()),
                }
            }
            if again {
                continue;
            }
            self.go_on(key, f, active).await?;
            let hash = root(&hashes);
            if f.hash.as_ref().is_some_and(|known| *known != hash) {
                return Err(Code::Changed.into());
            }
            let finished = self.call("/v1/files/finish", at().text("hash", &hash).end(), Some(key)).await?;
            match finished.status {
                200 => return self.sent(key, f, Some(&hash)).await,
                422 => {
                    forget(&mut hashes, &mut saved)?;
                    self.call("/v1/files/cancel", at().end(), Some(key)).await?;
                }
                404 | 409 => {}
                status => return Err(status_error(status).into()),
            }
        }
        Err(Code::Server.into())
    }
    /// 取りやめていたら、サーバーの分も消して終わる。別の [`Cloud`] で取りやめることもある
    async fn go_on(&self, key: &str, f: &Stored, active: &Active) -> Result<()> {
        let there = self.store.read(|tx| tx.get("SELECT 1 FROM files WHERE group_id = ? AND id = ?", [&f.group, &f.id], |_| Ok(())))?;
        if there.is_some() && !active.stop.get() {
            return Ok(());
        }
        self.cancel(key, &f.group, &f.id).await;
        Err(Code::Stopped.into())
    }
    async fn cancel(&self, key: &str, group: &str, id: &str) {
        // 届かなくても、7日で消える
        let _ = self.call("/v1/files/cancel", Json::new().text("group", group).text("id", id).end(), Some(key)).await;
    }
    /// サーバーが預かった。まとまりが見えなくなっていたものは、端末から消す
    async fn sent(&self, key: &str, f: &Stored, hash: Option<&str>) -> Result<()> {
        let gone = self.write_as(key, |tx| {
            // まだ送っていない書き込みが使っていても、まとまりが見えないので、どうせ断られる
            if tx.run(&format!("DELETE FROM files WHERE {SAME} AND gone = 1"), params![f.group, f.id, f.resend, f.lost])? > 0 {
                return Ok(true);
            }
            tx.run(
                &format!(
                    "UPDATE files SET state = 'here', hash = coalesce(?5, hash), sent = size, resend = 0, ask = 0, denied = 0, lost = NULL,
                     error = NULL, given = 0, unseen = NULL WHERE {SAME}"
                ),
                params![f.group, f.id, f.resend, f.lost, hash],
            )?;
            Ok(false)
        })?;
        if gone {
            self.collect().await?;
        }
        Ok(())
    }
    /// まとまりが見えない。使う変更を先に送ると断られて、本人に伝わる。中身は、預けていないので残す
    async fn refused(&self, key: &str, f: &Stored) -> Result<()> {
        self.write_as(key, |tx| {
            tx.run(&format!("DELETE FROM files WHERE {SAME} AND gone = 1"), params![f.group, f.id, f.resend, f.lost])?;
            tx.run(
                &format!("UPDATE files SET denied = 1, sent = 0, error = nullif(error, 'full') WHERE {SAME}"),
                params![f.group, f.id, f.resend, f.lost],
            )
        })?;
        self.collect().await.map(drop)
    }
    /// サーバーになく、使う版もない。自分が足したものは、書く前のことがあるので、まだ送っていないものとして 7 日残す。
    /// 受け取ったものは、ただの控えなので、置き場が足りなければ捨ててよい
    fn unwanted(&self, key: &str, f: &Stored) -> Result<()> {
        self.write_as(key, |tx| {
            tx.run(
                &format!(
                    "UPDATE files SET state = iif(added, 'unsent', 'here'), resend = 0, ask = 0, lost = NULL, sent = 0, at = ?5,
                       given = 0, unseen = NULL, error = nullif(error, 'full')
                     WHERE {SAME} AND gone = 0"
                ),
                params![f.group, f.id, f.resend, f.lost, self.outside.now()],
            )
            .map(drop)
        })
    }

    /// まだ送り終えていないファイルを取りやめる。そのファイルを使う、まだ送っていない書き込みも取り消し、件は前の版に戻る。
    /// もう預かられていれば、何もせずに false。サーバーから失われた中身を送り直しているときは、最後の1つかもしれないので、
    /// 書き込みだけを取り消して中身は残す。取り消す書き込みもなければ false
    pub async fn stop_file(&self, group: &str, id: &str) -> Result<bool> {
        enum Then {
            No,
            Kept,
            Dropped,
        }
        let me = self.me_now()?;
        let then = self.write_as(&me.key, |tx| {
            let read = |r: &Row<'_>| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?));
            let Some((state, resend)) = tx.get("SELECT state, resend FROM files WHERE group_id = ? AND id = ?", [group, id], read)? else {
                return Ok(Then::No);
            };
            if state != "unsent" {
                return Ok(Then::No);
            }
            let using: Vec<(i64, String)> = tx.all(
                "SELECT o.k, o.uid FROM outbox_files f JOIN outbox o ON o.k = f.k WHERE f.id = ?2 AND o.group_id = ?1 ORDER BY o.k",
                [group, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            for (k, uid) in &using {
                unlink_op(tx, group, *k, self.outside.now())?;
                tx.run("DELETE FROM outbox WHERE k = ?", [k])?;
                // 取り消した版は、「家族にする」に付けた、押した画面の版からも抜く
                tx.run(
                    "DELETE FROM outbox_shown WHERE ver = ? AND k IN (SELECT k FROM outbox WHERE group_id = ? AND id IS NULL)",
                    [uid, group],
                )?;
            }
            unmark_full(tx, group)?;
            // 使う版がほかにあるかを、尋ねてから送る。なければ送らずに済むので、置き場がいっぱいでも止まらない
            if resend {
                if using.is_empty() {
                    return Ok(Then::No);
                }
                tx.run("UPDATE files SET ask = 1, error = NULL WHERE group_id = ? AND id = ?", [group, id])?;
                return Ok(Then::Kept);
            }
            tx.run("DELETE FROM files WHERE group_id = ? AND id = ?", [group, id])?;
            Ok(Then::Dropped)
        })?;
        match then {
            Then::No => return Ok(false),
            Then::Kept => {
                self.changed();
                return Ok(true);
            }
            Then::Dropped => {}
        }
        // いま送っているなら、止める。サーバーの分は、止まってから消す
        let active = self.files.active.borrow().clone().filter(|a| a.at.0 == group && a.at.1 == id);
        if let Some(active) = &active {
            active.stop.set(true);
            active.stopped.notify_one();
        }
        self.collect().await?;
        self.changed();
        if active.is_none() {
            self.cancel(&me.key, group, id).await;
        }
        Ok(true)
    }

    // ---- 受け取る ----

    /// 中身を開く。一度開くと端末に残り、オフラインでも開ける。中身がどこにもなければ `NoFile`。
    /// from には、履歴やゴミ箱で受け取った、前の版のファイルを渡す。省くと、いまの件から探す
    pub async fn open_file(&self, group: &str, id: &str, from: Option<&FileRef>, progress: Option<Progress>) -> Result<Body> {
        let me = self.me_now()?;
        let (r, had) = self.find(&me, group, id, from).await?;
        if let Some(body) = had {
            return Ok(body);
        }
        if r.missing {
            return Err(Code::NoFile.into());
        }

        // 同じファイルを2回開いたら、1回だけ受け取る。受け取っていた呼び出しがやめたら、待っていた1つが続ける
        let at: Key = (group.into(), id.into());
        let getting = self.files.receiving.borrow_mut().entry(at.clone()).or_default().clone();
        /// 待つ人がいなくなったら、受け取っていないことにする
        struct Leave<'a>(&'a Files, Key, Rc<Getting>);
        impl Drop for Leave<'_> {
            fn drop(&mut self) {
                // 表、これ、呼び出しの手元、の3つだけなら、ほかに待つ人はいない
                if Rc::strong_count(&self.2) <= 3 {
                    self.0.receiving.borrow_mut().remove(&self.1);
                }
            }
        }
        let _leave = Leave(&self.files, at, getting.clone());
        if let Some(progress) = &progress {
            getting.watchers.borrow_mut().push(Rc::downgrade(progress));
        }
        let work = async || {
            let _slot = self.files.slots.acquire().await.map_err(|_| Code::Local)?;
            self.receive(&me, group, &r, &getting).await
        };
        getting.once.run(|| (), work).await
    }
    /// どのファイルか。端末にあれば、中身も
    pub(crate) async fn find(&self, me: &Account, group: &str, id: &str, from: Option<&FileRef>) -> Result<(FileRef, Option<Body>)> {
        let found = self.store.read(|tx| {
            let read = |r: &Row<'_>| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, bool>(2)?, r.get::<_, bool>(3)?));
            let sql = format!("SELECT size, hash, gone = 0 AND state IN ('here', 'unsent'), state = 'unsent' AND {ONLY_HERE} FROM files WHERE group_id = ? AND id = ?");
            let f = tx.get(&sql, [group, id], read)?;
            // まだ送っていない自分のものは、まとまりが見えなくなっても開ける。別のまとまりに足し直せるように
            if view(tx, &me.person, group)?.is_none() && !f.as_ref().is_some_and(|f| f.3) {
                return Ok(None);
            }
            if let Some((size, hash, true, _)) = f {
                return Ok(Some(FileRef { id: id.into(), size, hash: hash.unwrap_or_default(), missing: false }));
            }
            if from.is_some() {
                return Ok(from.cloned());
            }
            tx.get("SELECT id, size, hash, missing FROM refs WHERE group_id = ? AND id = ? ORDER BY item LIMIT 1", [group, id], |r| {
                Ok(FileRef { id: r.get(0)?, size: r.get(1)?, hash: r.get(2)?, missing: r.get(3)? })
            })
        })?;
        let r = found.ok_or(Code::NoFile)?;
        let had = self.store.tx(|tx| {
            let sql = format!(
                "SELECT {STORED} FROM files WHERE group_id = ? AND id = ? AND gone = 0 AND state IN ('here', 'unsent') AND (hash IS NULL OR hash = ?)"
            );
            let had = tx.get(&sql, [group, id, &r.hash], stored)?;
            if had.is_some() {
                tx.run("UPDATE files SET at = ? WHERE group_id = ? AND id = ?", params![self.outside.now(), group, id])?;
            }
            Ok(had)
        })?;
        if let Some(f) = had
            && let Some(body) = self.body(&f.body, f.size).await?
        {
            return Ok((r, Some(body)));
        }
        Ok((r, None))
    }
    fn received(&self, getting: &Getting, done: u64, size: u64) {
        getting.done.set(done);
        let watchers: Vec<Progress> = getting.watchers.borrow().iter().filter_map(Weak::upgrade).collect();
        for watch in watchers {
            watch(done, size);
        }
        self.changed();
    }
    /// 書く所を用意する。書いてよいのは、「受け取り中」の記録が指し、書く役を取れた中身だけ
    async fn begin(&self, me: &Account, group: &str, r: &FileRef) -> Result<Begun> {
        struct Old {
            state: String,
            body: String,
            same: bool,
        }
        let part = self.options.part_bytes;
        let size = u64::try_from(r.size).map_err(|_| Code::Server)?;
        let row = |tx: &Tx<'_>| {
            tx.get(
                "SELECT state, body, size = ? AND hash IS ? FROM files WHERE group_id = ? AND id = ?",
                params![r.size, r.hash, group, r.id],
                |r| Ok(Old { state: r.get(0)?, body: r.get(1)?, same: r.get(2)? }),
            )
        };
        loop {
            let old = self.store.read(row)?;
            // give_file が足している途中。行を書き換えると、渡されたファイルが片づけで消えるので、端末に残さずに受け取る
            if old.as_ref().is_some_and(|o| o.state == "adding") {
                let (bodies, name) = (self.store.bodies.clone(), new_id(&*self.outside));
                let at = name.clone();
                if let Some(mut to) = away(&*self.outside, move || bodies.create(&at)).await?? {
                    to.place = None;
                    self.files.dropped.set(true);
                    return Ok(Begun::Left(Sink::new(name, to, size, Vec::new())));
                }
                continue;
            }
            match &old {
                Some(old) if old.state == "unsent" => return Err(Code::NoFile.into()),
                // 待つ間に、別の Cloud が受け取り終えた
                Some(old) if old.state == "here" && old.same => {
                    if let Some(body) = self.body(&old.body, size).await? {
                        return Ok(Begun::Here(body));
                    }
                }
                // 前に受け取ったところまでは、もう一度受け取らない
                Some(old) if old.state == "getting" && old.same => {
                    if let Some(sink) = self.resume(me, group, r, &old.body, size, part).await? {
                        return Ok(Begun::Left(sink));
                    }
                }
                _ => {}
            }
            // 記録してから作る。逆だと、片づけに消される。ハッシュは、書く役を取り、はじめの部分を書き切ってから記録する。
            // それまでは、ほかの Cloud が「続きから」と判断しない
            let name = new_id(&*self.outside);
            let mine = self.write_as(&me.key, |tx| {
                let now = row(tx)?;
                if now.as_ref().map(|o| (&o.state, &o.body)) != old.as_ref().map(|o| (&o.state, &o.body)) {
                    return Ok(false);
                }
                tx.run(
                    "INSERT OR REPLACE INTO files VALUES (?1, ?2, ?3, NULL, 'getting', ?4, 0, ?5, ?3, 0, 0, 0, NULL, 0, 0, NULL, 0, NULL)",
                    params![group, r.id, r.size, name, self.outside.now()],
                )?;
                Ok(true)
            })?;
            if !mine {
                continue;
            }
            if old.is_some() {
                // 前の中身は、もうだれも指していないかもしれない
                self.files.dropped.set(true);
                self.clean_up().await;
            }
            let (bodies, at) = (self.store.bodies.clone(), name.clone());
            if let Some(to) = away(&*self.outside, move || bodies.create(&at)).await?? {
                return Ok(Begun::Left(Sink::new(name, to, size, Vec::new())));
            }
        }
    }
    /// 途中まで受け取ったものの続き。だれかが書いているか、もう使えなければ None
    async fn resume(&self, me: &Account, group: &str, r: &FileRef, name: &str, size: u64, part: u64) -> Result<Option<Sink>> {
        let (bodies, at) = (self.store.bodies.clone(), name.to_string());
        let Some(mut to) = away(&*self.outside, move || bodies.resume(&at)).await?? else { return Ok(None) };
        // 書く役を取ってから、もう一度見る。取るまでの間に、捨てられたか、受け取り終わって「ある」になったかもしれない
        let hashes: Option<Vec<String>> = self.write_as(&me.key, |tx| {
            let mine =
                "UPDATE files SET at = ?6 WHERE group_id = ?1 AND id = ?2 AND body = ?3 AND hash = ?4 AND size = ?5 AND state = 'getting'
                 AND NOT EXISTS (SELECT 1 FROM files f WHERE f.body = ?3 AND (f.group_id, f.id) <> (?1, ?2))";
            if tx.run(mine, params![group, r.id, name, r.hash, r.size, self.outside.now()])? == 0 {
                return Ok(None);
            }
            tx.all("SELECT hash FROM hashes WHERE body = ? ORDER BY n", [name], |r| r.get(0)).map(Some)
        })?;
        let Some(mut hashes) = hashes else { return Ok(None) };
        // 書き切っていない終わりは、捨てる
        let end = move |parts: usize| size.min(parts as u64 * part);
        let (to, hashes) = away(&*self.outside, move || -> std::io::Result<_> {
            while !hashes.is_empty() && end(hashes.len()) > to.len {
                hashes.pop();
            }
            to.cut(end(hashes.len()))?;
            Ok((to, hashes))
        })
        .await??;
        self.store.tx(|tx| tx.run("DELETE FROM hashes WHERE body = ? AND n >= ?", params![name, hashes.len() as i64]))?;
        Ok(Some(Sink::new(name.into(), to, size, hashes)))
    }
    async fn receive(&self, me: &Account, group: &str, r: &FileRef, getting: &Getting) -> Result<Body> {
        let mut sink = match self.begin(me, group, r).await? {
            Begun::Here(body) => return Ok(body),
            Begun::Left(sink) => sink,
        };
        let (name, size) = (sink.name.clone(), sink.size);
        self.received(getting, sink.to.len, size);

        sink = self.pull(me, group, r, sink, &|done| self.received(getting, done, size)).await?;
        if sink.to.len != size || sink.root() != r.hash {
            self.give_up(group, &r.id, &sink.name).await?;
            return Err(Code::Server.into());
        }
        if size == 0 {
            // ほかの大きさなら、部分ごとに書き切っている
            sink = away(&*self.outside, move || sink.to.flush(true).map(|()| sink)).await??;
        }
        let kept = self.write_as(&me.key, |tx| {
            if sink.to.place.is_some() {
                let mine = "UPDATE files SET state = 'here', hash = ? WHERE group_id = ? AND id = ? AND body = ? AND state = 'getting'";
                if tx.run(mine, [&r.hash, group, &r.id, &name])? > 0 {
                    return Ok(true);
                }
            }
            // 端末に残せなかった。置き場が足りないだけなら渡す。待つ間に、まとまりが見えなくなったのなら、渡さない
            if view(tx, &me.person, group)?.is_none() { Err(Code::NotFound.into()) } else { Ok(false) }
        });
        if !matches!(kept, Ok(true)) {
            self.collect().await?;
            kept?;
        }
        Ok(sink.to.body())
    }
    /// 残りを受け取って、書く。申告より多く届いたら、そこでやめる（大きさが size と合わなくなる）
    pub(crate) async fn pull(&self, me: &Account, group: &str, r: &FileRef, mut sink: Sink, tell: &dyn Fn(u64)) -> Result<Sink> {
        let (part, size, mut done) = (self.options.part_bytes, sink.size, sink.to.len);
        if done < size {
            let mut body = self.ask_file(me, group, r, done).await?;
            let mut buf = Vec::new();
            loop {
                let got = body.next().await.map_err(|_| Code::Offline)?;
                let ended = got.is_none();
                let mut got = got.unwrap_or_default();
                done += got.len() as u64;
                if done > size {
                    break;
                }
                while !got.is_empty() || (ended && !buf.is_empty()) {
                    // 部分の終わりか、まとまった量になるまでためる
                    let left = part - (sink.to.len + buf.len() as u64) % part;
                    let take = got.len().min(usize::try_from(left).unwrap_or(usize::MAX)).min(CHUNK - buf.len());
                    buf.extend(got.drain(..take));
                    if buf.len() == CHUNK || take as u64 == left || ended {
                        sink = self.keep(me, group, r, sink, std::mem::take(&mut buf)).await?;
                    }
                }
                if ended {
                    break;
                }
                tell(done);
            }
            if done < size {
                return Err(Code::Offline.into());
            }
        }
        Ok(sink)
    }
    async fn ask_file(&self, me: &Account, group: &str, r: &FileRef, from: u64) -> Result<Box<dyn crate::outside::Incoming>> {
        let mut wait = BUSY_MS;
        for n in 0.. {
            let wanted = Wanted { group, id: &r.id, hash: &r.hash };
            let Received { status, body } = self.net.receive(&me.key, wanted, from).await.map_err(|_| Code::Offline)?;
            if let Some(body) = body {
                return Ok(body);
            }
            if status != 503 || n >= RETRIES {
                return Err(status_error(status).into());
            }
            self.outside.sleep((wait * (0.5 + chance(&*self.outside) / 2.0)) as u64).await;
            wait *= 2.0;
        }
        Err(Code::Server.into())
    }
    /// 受け取った分を、書いて、記録する。端末に残せなければ、残すのをやめて続ける
    async fn keep(&self, me: &Account, group: &str, r: &FileRef, mut sink: Sink, buf: Vec<u8>) -> Result<Sink> {
        let part = self.options.part_bytes;
        let limit = self.options.keep_bytes;
        let name = sink.name.clone();
        let mut left = Some(buf);
        while let Some(buf) = left.take() {
            let full;
            (sink, full) = away(&*self.outside, move || sink.push(buf, part, limit)).await??;
            let Some(buf) = full else { break };
            // 置き場の外に書いているなら、置き場を空けても足りるとは限らない
            if sink.outside || !self.evict(&name, false).await? {
                if sink.to.place.take().is_none() {
                    return Err(Code::DeviceFull.into());
                }
                self.give_up(group, &r.id, &sink.name).await?;
            }
            left = Some(buf);
        }
        if sink.to.place.is_some() && sink.to.alone && sink.full < sink.hashes.len() {
            let there = self.write_as(&me.key, |tx| {
                // 置き場を空けるために捨てられたか、まとまりが見えなくなったか、別の Cloud が受け取り直した
                let mine = "UPDATE files SET hash = ? WHERE group_id = ? AND id = ? AND body = ? AND state = 'getting'";
                if tx.run(mine, [&r.hash, group, &r.id, &name])? == 0 {
                    return Ok(false);
                }
                for (n, hash) in sink.hashes.iter().enumerate().skip(sink.full) {
                    tx.run("INSERT OR REPLACE INTO hashes VALUES (?, ?, ?)", params![name, n as i64, hash])?;
                }
                Ok(true)
            })?;
            if there {
                sink.full = sink.hashes.len();
            } else {
                // あとは残さない
                sink.to.place = None;
                self.collect().await?;
            }
        }
        Ok(sink)
    }
    /// 受け取りかけを捨てる。別の Cloud のものは捨てない
    async fn give_up(&self, group: &str, id: &str, name: &str) -> Result<()> {
        self.store
            .tx(|tx| tx.run("DELETE FROM files WHERE group_id = ? AND id = ? AND state = 'getting' AND body = ?", [group, id, name]))?;
        self.collect().await.map(drop)
    }
}

enum Begun {
    /// もう端末にあった
    Here(Body),
    /// 残りを受け取る
    Left(Sink),
}
/// 受け取った分を書く所
pub(crate) struct Sink {
    /// 中身の名前。置き場の外なら、空
    name: String,
    pub to: Writing,
    /// 使う側が指定した場所。途中のことを、記録に残さない
    outside: bool,
    /// 全部の大きさ
    size: u64,
    /// いまの部分の、ここまでのハッシュ
    hash: Sha256,
    /// 終わった部分のハッシュ
    hashes: Vec<String>,
    /// そのうち、記録した数
    full: usize,
}
impl Sink {
    /// hashes は、to に書き終わっている部分の分
    pub fn new(name: String, to: Writing, size: u64, hashes: Vec<String>) -> Sink {
        Sink { name, outside: to.place.is_none(), to, size, hash: Sha256::new(), full: hashes.len(), hashes }
    }
    /// 全部のハッシュ
    pub fn root(&self) -> String {
        root(&self.hashes)
    }
    /// 1つの部分に収まる分を足す。置き場が足りなければ、足さずに返す
    pub fn push(mut self, buf: Vec<u8>, part: u64, limit: Option<u64>) -> std::io::Result<(Sink, Option<Vec<u8>>)> {
        if !self.to.push(&buf, limit)? {
            return Ok((self, Some(buf)));
        }
        self.hash.update(&buf);
        if self.to.len.is_multiple_of(part) || self.to.len == self.size {
            if self.to.place.is_some() {
                self.to.flush(self.hashes.is_empty())?;
            }
            self.hashes.push(hex(&self.hash.finalize_reset()));
        }
        Ok((self, None))
    }
}

#[cfg(test)]
#[path = "files_full_tests.rs"]
mod full_tests;

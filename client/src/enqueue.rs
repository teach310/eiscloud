//! 書いたものを、送信待ちに入れる

use rusqlite::{Row, params};

use crate::cloud::GroupView;
use crate::error::{Changed, Code, Result, WriteError};
use crate::files::{unlink_op, unmark_full};
use crate::json::Raw;
use crate::protocol::{CANCELS, DATA_BYTES, DATA_DEPTH, FILES, SHOWN, Scope, is_file_id, is_group_id, is_item_id, is_service, owner_of};
use crate::store::Tx;
use crate::wire::push_texts;

/// 書く前に、画面にあるはずの版
pub(crate) enum Seen {
    /// 見ない
    Any,
    /// None は、件がない
    Only(Option<String>),
}
pub(crate) enum Change {
    Group {
        group: String,
        service: String,
    },
    Put {
        group: String,
        id: String,
        /// JSON
        data: String,
        /// 本人が確認した共有の状態。送り直した分と、履歴から戻した分
        approved: Option<Scope>,
        files: Vec<String>,
        /// 先に決めた版。なければ、ここで決める
        ver: Option<String>,
        seen: Seen,
    },
    Delete {
        group: String,
        id: String,
        /// 呼ぶ側が決めた番号。なければ、ここで決める
        uid: Option<String>,
        seen: Seen,
    },
    Share {
        group: String,
        scope: Scope,
    },
}

/// 1つのまとまりの、届いた状態に、まだ送れていない変更を重ねたもの
pub(crate) fn view(tx: &Tx<'_>, person: &str, group: &str) -> Result<Option<GroupView>> {
    let stored = tx.get("SELECT service, owner, scope FROM groups WHERE k = ? AND ready = 1", [group], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    })?;
    let (service, owner, scope, mine) = match stored {
        Some((service, owner, scope)) => {
            let mine = owner == person;
            (service, owner, scope, mine)
        }
        None => match tx
            .get("SELECT service FROM outbox WHERE group_id = ? AND id IS NULL AND kind = 'group' LIMIT 1", [group], |r| r.get(0))?
        {
            Some(service) => (service, owner_of(group).into(), "private".into(), true),
            None => return Ok(None),
        },
    };
    let scope = last_share(tx, group)?.map_or(Scope::parse(&scope), |s| Some(s.scope)).ok_or(Code::Local)?;
    Ok(Some(GroupView { group: group.into(), service, owner, mine, scope }))
}

struct Share {
    k: i64,
    uid: String,
    scope: Scope,
    tried: bool,
    cancels: String,
}
/// そのまとまりの、まだ送れていない切り替えのうち、最後のもの
fn last_share(tx: &Tx<'_>, group: &str) -> Result<Option<Share>> {
    let read = |r: &Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?, r.get(4)?));
    // 共有は id がない。書いておくと、件が多くても、索引（outbox_item）でそこだけを見る
    let sql =
        "SELECT k, uid, scope, tried, cancels FROM outbox WHERE group_id = ? AND id IS NULL AND kind = 'share' ORDER BY k DESC LIMIT 1";
    let Some((k, uid, scope, tried, cancels)) = tx.get(sql, [group], read)? else { return Ok(None) };
    Ok(Some(Share { k, uid, scope: Scope::parse(&scope).ok_or(Code::Local)?, tried, cancels }))
}

pub(crate) struct Queue<'a> {
    pub tx: &'a Tx<'a>,
    pub person: &'a str,
    pub at: i64,
    pub merge_ms: i64,
    pub new_id: &'a dyn Fn() -> String,
}

/// 送信待ちに足す1つ。使わない項目は空
#[derive(Default)]
struct Entry<'a> {
    kind: &'a str,
    id: Option<&'a str>,
    data: Option<&'a str>,
    scope: Option<&'a str>,
    base: Option<i64>,
    base_ver: Option<&'a str>,
    seen: Option<&'a str>,
    cancels: Option<&'a str>,
    since: i64,
}

impl Queue<'_> {
    pub fn add(&self, changes: &[Change]) -> std::result::Result<(), WriteError> {
        let mut changed: Vec<Changed> = Vec::new();
        // この書き込みで、付ける版が変わった「家族にする」のまとまり
        let mut pressed: Vec<String> = Vec::new();
        for c in changes {
            let uid = match c {
                Change::Put { ver: Some(ver), .. } => ver.clone(),
                Change::Delete { uid: Some(uid), .. } => {
                    self.check_uid(uid)?;
                    uid.clone()
                }
                _ => (self.new_id)(),
            };
            match c {
                Change::Group { group, service } => {
                    if !is_group_id(group) || !is_service(service) {
                        return Err(Code::Invalid.into());
                    }
                    self.append(&uid, service, group, &Entry { kind: "group", since: self.at, ..Entry::default() })?;
                }
                Change::Share { group, scope } => self.share(&uid, group, *scope, &mut pressed)?,
                Change::Put { group, id, .. } | Change::Delete { group, id, .. } => match self.item(&uid, group, id, c)? {
                    Wrote::Changed => {
                        let at = Changed { group: group.clone(), id: id.clone() };
                        if !changed.contains(&at) {
                            changed.push(at);
                        }
                    }
                    Wrote::Pressed if !pressed.contains(group) => pressed.push(group.clone()),
                    Wrote::Pressed | Wrote::Done => {}
                },
            }
        }
        if !changed.is_empty() {
            return Err(WriteError { code: Code::Changed, changed });
        }
        // 「家族にする」は、いつもまとまりの変更の最後に送る。届いたときの画面にない中身を、家族に見せないため。
        // 一度送ろうとしたものも動かしてよい（先に届いていれば、uid で見分けて2回目は無視される）
        for group in &pressed {
            let Some(share) = last_share(self.tx, group)? else { continue };
            // 押したあとに上限を超えたら、入らない分は付けない。サーバーが断るので、本人に伝わる
            self.tx.run(
                "DELETE FROM outbox_shown WHERE k = ?1 AND pos > (SELECT pos FROM outbox_shown WHERE k = ?1 ORDER BY pos LIMIT 1 OFFSET ?2)",
                params![share.k, SHOWN as i64 - 1],
            )?;
            self.move_to_end(share.k)?;
        }
        Ok(())
    }

    /// 呼ぶ側が決めた番号は、サーバーが受け取る形で、まだ送信待ちにないもの
    fn check_uid(&self, uid: &str) -> Result<()> {
        let used = || self.tx.get("SELECT 1 FROM outbox WHERE uid = ?", [uid], |_| Ok(()));
        if is_item_id(uid) && used()?.is_none() { Ok(()) } else { Err(Code::Invalid.into()) }
    }
    fn next(&self) -> Result<i64> {
        let n = self.tx.number("n")? + 1;
        self.tx.set_number("n", n)?;
        Ok(n)
    }
    fn append(&self, uid: &str, service: &str, group: &str, e: &Entry<'_>) -> Result<i64> {
        let k = self.next()?;
        self.tx.run(
            "INSERT INTO outbox VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, 0)",
            params![k, uid, e.kind, service, group, self.at, e.id, e.data, e.scope, e.base, e.base_ver, e.seen, e.cancels, e.since],
        )?;
        Ok(k)
    }
    fn remove(&self, k: i64) -> Result<()> {
        self.tx.run("DELETE FROM outbox WHERE k = ?", [k]).map(drop)
    }
    fn move_to_end(&self, k: i64) -> Result<()> {
        self.tx.run("UPDATE outbox SET k = ? WHERE k = ?", [self.next()?, k]).map(drop)
    }

    fn share(&self, uid: &str, group: &str, scope: Scope, pressed: &mut Vec<String>) -> Result<()> {
        if !is_group_id(group) {
            return Err(Code::Invalid.into());
        }
        let g = view(self.tx, self.person, group)?.ok_or(Code::NotFound)?;
        if !g.mine {
            return Err(Code::Forbidden.into());
        }
        self.tx.run("DELETE FROM held WHERE kind = 'share' AND group_id = ?", [group])?;
        if g.scope == scope {
            return Ok(());
        }
        let base: Option<(i64, String)> =
            self.tx.get("SELECT rev, scope FROM groups WHERE k = ?", [group], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let seen = self.tx.text("seen")?;
        let append = |cancels: &str| {
            let entry = Entry {
                kind: "share",
                scope: Some(scope.as_str()),
                base: Some(base.as_ref().map_or(0, |b| b.0)),
                seen: seen.as_deref(),
                cancels: Some(cancels),
                since: self.at,
                ..Entry::default()
            };
            self.append(uid, &g.service, group, &entry)
        };
        let last = last_share(self.tx, group)?;
        if let Some(last) = last.filter(|s| scope == Scope::Private && s.scope == Scope::Family) {
            // まだ届いたと分かっていない「家族にする」を取り消す。残して後ろに「自分だけ」を足すと、
            // その2つの間だけ「家族」になり、いまの中身が家族の履歴に残ってしまう
            self.remove(last.k)?;
            pressed.retain(|g| g != group);
            let before = last_share(self.tx, group)?;
            let from = before.as_ref().map_or(0, |b| b.k);
            let after: Vec<i64> = self.tx.all(
                "SELECT k FROM outbox WHERE group_id = ? AND k > ? AND id IS NOT NULL ORDER BY k",
                params![group, from],
                |r| r.get(0),
            )?;
            let family = match before {
                Some(b) => b.scope == Scope::Family,
                None => base.as_ref().is_some_and(|b| b.1 == Scope::Family.as_str()),
            };
            if last.tried || family {
                let older = Raw::parse(&last.cancels).and_then(|v| v.array(CANCELS)).ok_or(Code::Local)?;
                let mut cancels = vec![last.uid];
                cancels.extend(older.into_iter().filter_map(|v| Some(v.string()?.into_owned())));
                cancels.truncate(CANCELS);
                let mut json = String::new();
                push_texts(&mut json, &cancels);
                append(&json)?;
            }
            for k in after {
                self.tx.run("UPDATE outbox SET scope = 'private' WHERE k = ? AND kind = 'put'", [k])?;
                self.move_to_end(k)?;
            }
            return Ok(());
        }
        let k = append("[]")?;
        if scope == Scope::Family {
            self.press(k, group)?;
            pressed.retain(|g| g != group);
            pressed.push(group.into());
        }
        Ok(())
    }
    /// いま画面にある、そのまとまりの件の版を、「家族にする」に付ける。まだ送れていない書き込みは、その uid が版になる
    fn press(&self, k: i64, group: &str) -> Result<()> {
        self.tx.run(
            "INSERT INTO outbox_shown SELECT ?, id, ver, row_number() OVER (ORDER BY id) FROM items WHERE group_id = ? AND deleted = 0",
            params![k, group],
        )?;
        self.tx.each("SELECT id, uid, kind FROM outbox WHERE group_id = ? AND id IS NOT NULL ORDER BY k", [group], |r| {
            let (id, uid, kind): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            self.show(k, &id, (kind == "put").then_some(uid.as_str()))?;
            Ok(true)
        })?;
        let shown: i64 = self.tx.get("SELECT count(*) FROM outbox_shown WHERE k = ?", [k], |r| r.get(0))?.unwrap_or(0);
        if shown > SHOWN as i64 { Err(Code::TooLarge.into()) } else { Ok(()) }
    }
    /// 押した画面の版を入れ替える。ver がなければ抜く
    fn show(&self, k: i64, id: &str, ver: Option<&str>) -> Result<()> {
        match ver {
            None => self.tx.run("DELETE FROM outbox_shown WHERE k = ? AND id = ?", params![k, id]),
            Some(ver) => self.tx.run(
                "INSERT INTO outbox_shown VALUES (?1, ?2, ?3, (SELECT coalesce(max(pos), 0) + 1 FROM outbox_shown WHERE k = ?1))
                 ON CONFLICT (k, id) DO UPDATE SET ver = excluded.ver",
                params![k, id, ver],
            ),
        }
        .map(drop)
    }

    fn item(&self, uid: &str, group: &str, id: &str, change: &Change) -> Result<Wrote> {
        if !is_group_id(group) {
            return Err(Code::Invalid.into());
        }
        let g = view(self.tx, self.person, group)?.ok_or(Code::NotFound)?;
        if !is_item_id(id) {
            return Err(Code::Invalid.into());
        }
        struct Last {
            k: i64,
            uid: String,
            base: i64,
            base_ver: Option<String>,
            put: bool,
            tried: bool,
            since: i64,
        }
        let last = self.tx.get(
            "SELECT k, uid, base, base_ver, kind = 'put', tried, since FROM outbox WHERE group_id = ? AND id = ? ORDER BY k DESC LIMIT 1",
            [group, id],
            |r| {
                let (k, uid, base, base_ver) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                Ok(Last { k, uid, base, base_ver, put: r.get(4)?, tried: r.get(5)?, since: r.get(6)? })
            },
        )?;
        if let Change::Put { seen: Seen::Only(seen), .. } | Change::Delete { seen: Seen::Only(seen), .. } = change {
            let now = match &last {
                Some(last) => last.put.then(|| last.uid.clone()),
                None => self.tx.get("SELECT ver FROM items WHERE group_id = ? AND id = ? AND deleted = 0", [group, id], |r| r.get(0))?,
            };
            if now != *seen {
                return Ok(Wrote::Changed);
            }
        }
        // 送れていない変更の上に書くときは、その変更を書いたときに見ていた版を引き継ぐ
        let (base, base_ver) = match &last {
            Some(last) => (last.base, last.base_ver.clone()),
            None => self
                .tx
                .get("SELECT iif(other, 0, rev), ver FROM items WHERE group_id = ? AND id = ?", [group, id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .unwrap_or((0, None)),
        };
        let seen = Entry { id: Some(id), base: Some(base), base_ver: base_ver.as_deref(), since: self.at, ..Entry::default() };
        if let Change::Put { data, approved, files, .. } = change {
            let data = Raw::parse(data).and_then(|v| v.rewrite(DATA_DEPTH)).ok_or(Code::Invalid)?;
            if data.len() > DATA_BYTES {
                return Err(Code::TooLarge.into());
            }
            let twice = files.iter().enumerate().any(|(n, f)| files[..n].contains(f));
            if files.len() > FILES || twice || !files.iter().all(|f| is_file_id(f)) {
                return Err(Code::Invalid.into());
            }
            // 続けて書いた分をまとめる。古いほうを抜いて後ろに足すので、間にある「自分だけ」への切り替えを追い越さない。
            // 本人が選んで送り直した分や、履歴から戻した分はまとめない。前後の版も履歴に残す
            let merged = last.filter(|l| approved.is_none() && l.put && !l.tried && (self.at - l.since).abs() < self.merge_ms);
            if let Some(last) = &merged {
                unlink_op(self.tx, group, last.k, self.at)?;
                self.remove(last.k)?;
            }
            let since = if approved.is_some() { 0 } else { merged.as_ref().map_or(self.at, |l| l.since) };
            let scope = approved.unwrap_or(g.scope).as_str();
            let k = self.append(uid, &g.service, group, &Entry { kind: "put", data: Some(&data), scope: Some(scope), since, ..seen })?;
            for (pos, file) in files.iter().enumerate() {
                // 一度見えなくなったまとまりが、また見えている。送り終えても端末に残す。また見えなくなれば、そのときに決め直す
                self.tx.run("UPDATE files SET gone = 0 WHERE group_id = ? AND id = ? AND gone = 1", [group, file])?;
                self.tx.run("INSERT INTO outbox_files VALUES (?, ?, ?)", params![k, pos as i64, file])?;
            }
            // まとめた古いほうだけが使っていたファイル。新しいほうに付いているものの印は、そのまま
            if merged.is_some() {
                unmark_full(self.tx, group)?;
            }
        } else {
            self.append(uid, &g.service, group, &Entry { kind: "delete", ..seen })?;
        }
        // 共有を押したあとに書いた分は、新しい版に入れ替え、消した分は抜く。別の端末から届いた版は足さない
        let Some(share) = last_share(self.tx, group)?.filter(|s| s.scope == Scope::Family) else { return Ok(Wrote::Done) };
        self.show(share.k, id, matches!(change, Change::Put { .. }).then_some(uid))?;
        Ok(Wrote::Pressed)
    }
}

enum Wrote {
    Done,
    /// まだ送れていない「家族にする」の版も入れ替えた
    Pressed,
    /// 見ていた版から変わっていたので、書かなかった
    Changed,
}

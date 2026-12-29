//! サーバーが古い時点に戻っていたとき。この端末が持っているものを全部送り直してから、はじめから受け取り直す。
//! 途中で切れたら最初からやり直す（同じものを2回送っても1回分になる）

use rusqlite::params;

use crate::cloud::{Cloud, SEND_BYTES};
use crate::error::{Code, Result};
use crate::files;
use crate::protocol::{OPS_PER_REQUEST, Scope, Status};
use crate::store::Tx;
use crate::wire::{Account, Fields, FileRef, Json, status};

/// 送り直しで入れられなかったもの。中身は手元にあるので、名前だけを覚える
#[derive(Default)]
struct Stuck {
    groups: Vec<(String, Status)>,
    items: Vec<StuckItem>,
}
struct StuckItem {
    group: String,
    id: String,
    scope: Scope,
    reason: Status,
}

/// 1回に送る分
struct Part<K> {
    /// 送る JSON の配列
    json: String,
    keys: Vec<K>,
}
impl<K> Part<K> {
    fn new() -> Part<K> {
        Part { json: "[".into(), keys: Vec::new() }
    }
    /// 入らなければ false
    fn push(&mut self, json: &str, key: K) -> bool {
        if !self.keys.is_empty() {
            if self.keys.len() >= OPS_PER_REQUEST || self.json.len() + json.len() > SEND_BYTES {
                return false;
            }
            self.json.push(',');
        }
        self.json.push_str(json);
        self.keys.push(key);
        true
    }
    fn end(mut self) -> (String, Vec<K>) {
        self.json.push(']');
        (self.json, self.keys)
    }
}
/// 送ったもの。scope は、送った共有の状態
struct SentItem {
    group: String,
    id: String,
    scope: Scope,
    deleted: bool,
}

impl Cloud {
    pub(crate) async fn recover(&self, me: &Account, token: &str) -> Result<()> {
        let mut stuck = Stuck::default();
        // 1回ごとに読む。受け取った分が入ると印が変わるので、印が同じ間は、送り始めたときの姿のまま
        let mut after = String::new();
        loop {
            let Some((json, keys)) = self.store.read(|tx| self.groups_part(tx, token, &after))? else { return Ok(()) };
            let Some(last) = keys.last() else { break };
            after.clone_from(last);
            let reply = self.send_again(me, token, &json, "[]").await?;
            let results = statuses(&reply, "groups", keys.len())?;
            stuck.groups.extend(keys.into_iter().zip(results).filter(|(_, s)| *s == Status::Unseen));
        }
        let mut after = (String::new(), String::new());
        loop {
            let Some((json, keys)) = self.store.read(|tx| self.items_part(tx, token, &after))? else { return Ok(()) };
            let Some(last) = keys.last() else { break };
            after = (last.group.clone(), last.id.clone());
            let reply = self.send_again(me, token, "[]", &json).await?;
            for (sent, reason) in keys.iter().zip(statuses(&reply, "items", keys.len())?) {
                if reason != Status::Ok && !sent.deleted {
                    stuck.items.push(StuckItem { group: sent.group.clone(), id: sent.id.clone(), scope: sent.scope, reason });
                }
            }
        }
        let reply = self.send_again(me, token, "[]", "[]").await?;
        let next = Fields::parse(&reply)?.text("token")?;
        self.restart(me, Some(token), &next, Some(&stuck))
    }

    async fn send_again(&self, me: &Account, token: &str, groups: &str, items: &str) -> Result<String> {
        let body = Json::new().text("token", token).raw("groups", groups).raw("items", items).raw("tab", "null").end();
        let reply = self.call("/v1/recover", body, Some(&me.key)).await?;
        match reply.status {
            200 => Ok(reply.body),
            401 => Err(Code::Unregistered.into()),
            _ => Err(Code::Server.into()),
        }
    }

    /// 同期の印が変わっていたら None
    fn groups_part(&self, tx: &Tx<'_>, token: &str, after: &str) -> Result<Option<(String, Vec<String>)>> {
        if tx.text("token")?.as_deref() != Some(token) {
            return Ok(None);
        }
        let mut part = Part::new();
        tx.each("SELECT k, service, scope, stamp, rev FROM groups WHERE k > ? ORDER BY k", [after], |r| {
            let group: String = r.get(0)?;
            let json = Json::new()
                .text("group", &group)
                .text("service", r.get_ref(1)?.as_str().map_err(|_| Code::Local)?)
                .text("scope", r.get_ref(2)?.as_str().map_err(|_| Code::Local)?)
                .int("stamp", r.get(3)?)
                .int("rev", r.get(4)?)
                .end();
            Ok(part.push(&json, group))
        })?;
        Ok(Some(part.end()))
    }
    fn items_part(&self, tx: &Tx<'_>, token: &str, after: &(String, String)) -> Result<Option<(String, Vec<SentItem>)>> {
        if tx.text("token")?.as_deref() != Some(token) {
            return Ok(None);
        }
        let mut part = Part::new();
        // 受け取りの途中で、まとまりだけが新しいと、この件が「家族」になる前のものか分からない
        let sql = "SELECT i.group_id, i.id, i.deleted, c.data, i.ver, i.was, i.stamp, i.rev, i.born, i.known, g.mark = i.mark AND g.scope = 'family'
                   FROM items i JOIN contents c USING (n) JOIN groups g ON g.k = i.group_id
                   WHERE (i.group_id, i.id) > (?, ?) ORDER BY i.group_id, i.id";
        tx.each(sql, [&after.0, &after.1], |r| {
            let (group, id, deleted): (String, String, bool) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let scope = if r.get(10)? { Scope::Family } else { Scope::Private };
            let json = Json::new()
                .text("group", &group)
                .text("id", &id)
                .flag("deleted", deleted)
                .raw("data", r.get_ref(3)?.as_str().map_err(|_| Code::Local)?)
                .text("ver", &r.get::<_, String>(4)?)
                .maybe("was", r.get::<_, Option<String>>(5)?.as_deref())
                .int("stamp", r.get(6)?)
                .int("rev", r.get(7)?)
                .int("born", r.get(8)?)
                .some("known", r.get::<_, Option<String>>(9)?.as_deref())
                .files("files", &refs(tx, &group, &id)?)
                .text("scope", scope.as_str())
                .end();
            Ok(part.push(&json, SentItem { group, id, scope, deleted }))
        })?;
        Ok(Some(part.end()))
    }

    /// はじめから受け取り直す。受け取り終えるまで、いまあるものは画面に出し続け、最後に、届かなかったものを消す
    pub(crate) fn restart_empty(&self, me: &Account, from: Option<&str>, token: &str) -> Result<()> {
        self.restart(me, from, token, None)
    }
    fn restart(&self, me: &Account, from: Option<&str>, token: &str, rewound: Option<&Stuck>) -> Result<()> {
        self.write_as(&me.key, |tx| {
            if tx.text("token")?.as_deref() != from {
                return Ok(());
            }
            if let (Some(stuck), Some(from)) = (rewound, from) {
                keep(tx, stuck)?;
                // いま画面にあるのは、失われた時点の姿。まだ届いていない共有も、受け取り終える前に押す共有も、
                // 失われた時点の印を付けて、サーバーに断ってもらう。seen は受け取りの途中だと古く、失われていないことがある
                tx.set_text("seen", from)?;
                tx.run("UPDATE outbox SET seen = ? WHERE kind = 'share'", [from])?;
                files::rewound(tx, &me.person, from)?;
            }
            tx.run("UPDATE groups SET seq = 0", [])?;
            tx.run("UPDATE items SET seq = 0", [])?;
            tx.set_number("mark", tx.number("mark")? + 1)?;
            tx.set_flag("sweep", true)?;
            tx.set_text("token", token)
        })?;
        self.changed();
        Ok(())
    }
}

/// 「送れなかった分」に入れる
fn keep(tx: &Tx<'_>, stuck: &Stuck) -> Result<()> {
    for (group, reason) in &stuck.groups {
        tx.run(
            "INSERT OR REPLACE INTO held SELECT 'r-' || k, 'share', service, k, '', 'null', 'family', ?, stamp FROM groups WHERE k = ?",
            params![reason.as_str(), group],
        )?;
    }
    for StuckItem { group, id, scope, reason } in &stuck.items {
        tx.run(
            "INSERT OR REPLACE INTO held
             SELECT 'r-' || i.ver, 'put', g.service, i.group_id, i.id, c.data, ?, ?, i.stamp FROM items i JOIN contents c USING (n) JOIN groups g ON g.k = i.group_id
             WHERE i.group_id = ? AND i.id = ?",
            params![scope.as_str(), reason.as_str(), group, id],
        )?;
        tx.run(
            "INSERT INTO held_files SELECT 'r-' || i.ver, r.pos, r.id FROM items i JOIN refs r ON r.group_id = i.group_id AND r.item = i.id
             WHERE i.group_id = ? AND i.id = ?",
            [group, id],
        )?;
    }
    Ok(())
}

/// 件が使うファイル
pub(crate) fn refs(tx: &Tx<'_>, group: &str, item: &str) -> Result<Vec<FileRef>> {
    tx.all("SELECT id, size, hash, missing FROM refs WHERE group_id = ? AND item = ? ORDER BY pos", [group, item], |r| {
        Ok(FileRef { id: r.get(0)?, size: r.get(1)?, hash: r.get(2)?, missing: r.get(3)? })
    })
}

/// 送った順の結果
fn statuses(reply: &str, key: &str, count: usize) -> Result<Vec<Status>> {
    let list = Fields::parse(reply)?.list(key)?.into_iter().map(status).collect::<Result<Vec<_>>>()?;
    if list.len() == count { Ok(list) } else { Err(Code::Server.into()) }
}

//! サーバーの返事を、手元の記録に入れる

use std::cell::Cell;

use rusqlite::{Row, params};

use crate::error::{Code, Result};
use crate::files;
use crate::protocol::Status;
use crate::store::Tx;
use crate::wire::{Fields, GroupRow, ItemRow, status};

pub(crate) struct Receiver<'a> {
    pub tx: &'a Tx<'a>,
    pub person: &'a str,
    pub now: i64,
    /// 消したファイルの中身が、まだ置き場にある
    pub dropped: &'a Cell<bool>,
}

impl Receiver<'_> {
    /// asked は、送ったときの同期の印。その間に別の [`crate::Cloud`] が進めていたら、何も入れずに false
    pub fn page(&self, asked: Option<&str>, res: &Fields<'_>) -> Result<bool> {
        let tx = self.tx;
        // 結果だけ入れると、中身は新しいのに印が古いままになり、その間の控えに戻されても気づけない。
        // 変更は送信待ちに残り、もう一度送っても1回分になる
        if tx.text("token")?.as_deref() != asked {
            return Ok(false);
        }
        let mark = tx.number("mark")?;
        for r in res.list("results")? {
            self.result(&Fields::of(Some(r))?, mark)?;
        }
        for row in res.list("rows")? {
            let row = Fields::of(Some(row))?;
            match row.text("t")?.as_str() {
                "group" => self.group(&GroupRow::read(&row)?, mark, false)?,
                "item" => self.item(&ItemRow::read(&row)?, mark, false)?,
                _ => self.drop_group(&row.text("group")?)?,
            }
        }
        let token = res.text("token")?;
        tx.set_text("token", &token)?;
        if res.flag("more") {
            return Ok(true);
        }
        // 途中のページでは、まだ届いていない件があるので、「ここまで見た」とは言わない
        tx.set_text("seen", &token)?;

        // ここまで来たら、サーバーのある時点の姿が全部そろっている
        let sweep = tx.flag("sweep")?;
        if sweep {
            for group in tx.all("SELECT k FROM groups WHERE mark <> ?", [mark], |r| r.get::<_, String>(0))? {
                self.drop_group(&group)?;
            }
        }
        tx.run("UPDATE groups SET ready = 1 WHERE ready = 0", [])?;
        files::check(tx, self.now, self.dropped)?;
        if sweep {
            tx.run("DELETE FROM items WHERE mark <> ?", [mark])?;
            tx.set_flag("sweep", false)?;
        }
        Ok(true)
    }

    fn result(&self, r: &Fields<'_>, mark: i64) -> Result<()> {
        struct Sent {
            k: i64,
            kind: String,
            group: String,
            id: Option<String>,
        }
        let tx = self.tx;
        let uid = r.text("uid")?;
        let read = |r: &Row<'_>| Ok(Sent { k: r.get(0)?, kind: r.get(1)?, group: r.get(2)?, id: r.get(3)? });
        // なければ、別の Cloud が先に受け取った
        let Some(op) = tx.get("SELECT k, kind, group_id, id FROM outbox WHERE uid = ?", [&uid], read)? else { return Ok(()) };
        let status = status(r.get("status").ok_or(Code::Server)?)?;
        if status == Status::NoFile && op.kind == "put" && files::send_first(tx, &op.group, op.k)? {
            return Ok(());
        }
        if status != Status::Ok {
            tx.run(
                "INSERT OR REPLACE INTO held
                 SELECT uid, kind, service, group_id, coalesce(id, ''), coalesce(data, 'null'), scope, ?, at FROM outbox
                 WHERE k = ? AND (kind = 'put' OR (kind = 'share' AND scope = 'family'))",
                params![status.as_str(), op.k],
            )?;
            tx.run("INSERT INTO held_files SELECT ?, pos, id FROM outbox_files WHERE k = ?", params![uid, op.k])?;
        }
        tx.run("DELETE FROM outbox WHERE k = ?", [op.k])?;
        if r.get("group").is_some() {
            self.group(&GroupRow::read(&Fields::of(r.get("group"))?)?, mark, true)?;
        }
        let Some(item) = r.get("item") else {
            if op.kind == "delete" && status == Status::Ok {
                tx.run("DELETE FROM items WHERE group_id = ? AND id = ?", params![op.group, op.id])?;
            }
            return Ok(());
        };
        let item = ItemRow::read(&Fields::of(Some(item))?)?;
        self.item(&item, mark, true)?;
        // 続けて書いた分は、いま入った版を見て書いている。控えから戻すと、どの端末が書いたかはサーバーから失われる
        if op.kind == "put" && item.ver == uid {
            tx.run("UPDATE outbox SET base_ver = ? WHERE group_id = ? AND id = ? AND k > ?", params![uid, op.group, op.id, op.k])?;
        }
        Ok(())
    }

    fn group(&self, row: &GroupRow, mark: i64, from_result: bool) -> Result<()> {
        let tx = self.tx;
        let read = |r: &Row<'_>| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?));
        let old = tx.get("SELECT seq, ready FROM groups WHERE k = ?", [&row.group], read)?;
        if old.is_some_and(|(seq, _)| row.seq <= seq) {
            return tx.run("UPDATE groups SET mark = ? WHERE k = ?", params![mark, row.group]).map(drop);
        }
        if row.scope == crate::protocol::Scope::Family {
            // 別の端末から共有された。取りやめたことを、もう伝えなくてよい
            tx.run("DELETE FROM held WHERE kind = 'share' AND group_id = ?", [&row.group])?;
            // 中の件は、このあと全部届き直す。それまでは「自分だけ」のころの中身かもしれないので、印を外しておく
            tx.run("UPDATE items SET mark = -1 WHERE group_id = ?", [&row.group])?;
        }
        let mine = row.owner == self.person;
        // 家族のまとまりは、共有され直すたびに中身を丸ごと受け取り直す。
        // 「自分だけ」の間に消えた件は、そのことが家族には届かないため
        if old.is_some() && !mine {
            self.delete_group(&row.group)?;
            files::group_again(tx, &row.group)?;
        }
        let ready = mine && old.map_or(from_result, |(_, ready)| ready);
        tx.run(
            "INSERT OR REPLACE INTO groups VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![row.group, row.service, row.owner, row.scope.as_str(), row.stamp, row.seq, row.seq, ready, mark],
        )?;
        Ok(())
    }

    fn item(&self, row: &ItemRow, mark: i64, from_result: bool) -> Result<()> {
        let tx = self.tx;
        if from_result {
            let read = |r: &Row<'_>| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?));
            match tx.get("SELECT owner, seq FROM groups WHERE k = ?", [&row.group], read)? {
                Some((owner, seq)) if owner == self.person || row.seq >= seq => {}
                _ => return Ok(()),
            }
        }
        let old: Option<i64> = tx.get("SELECT seq FROM items WHERE group_id = ? AND id = ?", [&row.group, &row.id], |r| r.get(0))?;
        if old.is_some_and(|seq| row.seq <= seq) {
            return tx.run("UPDATE items SET mark = ? WHERE group_id = ? AND id = ?", params![mark, row.group, row.id]).map(drop);
        }
        // 中身と、使うファイルの行は、前の件と一緒に消える
        tx.run("DELETE FROM items WHERE group_id = ? AND id = ?", [&row.group, &row.id])?;
        tx.run(
            "INSERT INTO items VALUES (NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0)",
            params![row.group, row.id, row.deleted, row.ver, row.stamp, row.rev, row.born, row.seq, row.was, row.known, mark],
        )?;
        tx.run("INSERT INTO contents VALUES (last_insert_rowid(), ?)", [&row.data])?;
        for (pos, f) in row.files.iter().enumerate() {
            tx.run(
                "INSERT INTO refs VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![row.group, row.id, pos as i64, f.id, f.size, f.hash, f.missing],
            )?;
            if f.missing {
                files::missing(tx, &row.group, f)?;
            }
        }
        Ok(())
    }

    /// まとまりが見えなくなった
    fn drop_group(&self, group: &str) -> Result<()> {
        self.delete_group(group)?;
        files::group_gone(self.tx, group, self.now, self.dropped)
    }
    fn delete_group(&self, group: &str) -> Result<()> {
        self.tx.run("DELETE FROM items WHERE group_id = ?", [group])?;
        self.tx.run("DELETE FROM groups WHERE k = ?", [group]).map(drop)
    }
}

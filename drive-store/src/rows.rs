//! 控えの行と、`old/` に残したもの

use eisdrive::Hash;
use eisdrive::node::{Kind, Node};
use eisdrive::off::{Off, Stage};
use eisdrive::state::{Blob, Row, Rows, Spot, Stat};
use eisdrive_disk::write::Old;
use rusqlite::{Connection, params};

use crate::Left;
use crate::codec::{read_strings, strings};
use crate::error::{Error, Result};

pub(crate) fn hash(bytes: Vec<u8>) -> Result<Hash> {
    bytes.try_into().map_err(|_| Error::Corrupt)
}

fn flag(v: i64) -> Result<bool> {
    match v {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::Corrupt),
    }
}

pub(crate) fn stage_code(stage: Stage) -> i64 {
    match stage {
        Stage::Removing => 0,
        Stage::Removed => 1,
    }
}

pub(crate) fn put_off(db: &Connection, space: i64, id: &str, stage: Option<Stage>) -> Result<()> {
    match stage {
        Some(stage) => db.prepare_cached("INSERT OR REPLACE INTO offs (space, id, stage) VALUES (?, ?, ?)")?.execute(params![
            space,
            id,
            stage_code(stage)
        ])?,
        None => db.prepare_cached("DELETE FROM offs WHERE space = ? AND id = ?")?.execute(params![space, id])?,
    };
    Ok(())
}

pub(crate) fn off(db: &Connection, space: i64) -> Result<Off> {
    let mut stmt = db.prepare_cached("SELECT id, stage FROM offs WHERE space = ?")?;
    let mut found = stmt.query([space])?;
    let mut out = Off::new();
    while let Some(r) = found.next()? {
        let stage = match r.get::<_, i64>(1)? {
            0 => Stage::Removing,
            1 => Stage::Removed,
            _ => return Err(Error::Corrupt),
        };
        out.insert(r.get(0)?, stage);
    }
    Ok(out)
}

pub(crate) fn put(db: &Connection, space: i64, id: &str, row: &Row) -> Result<()> {
    let Row { node, blob, spot, mine, again, confirmed, sent_at, fixes } = row;
    let kind = match node.kind {
        Kind::Dir => 0,
        Kind::File => 1,
    };
    db.prepare_cached(
        "INSERT OR REPLACE INTO rows (space, id, kind, name, parent, place, content, past, made, mtime, exec,
            blob_file, blob_hash, blob_size, spot_parent, spot_name, ino, size, spot_mtime, ctime, seen,
            mine, again, confirmed, sent_at, fixes, fixes_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21,
            ?22, ?23, ?24, ?25, ?26, ?27)",
    )?
    .execute(params![
        space,
        id,
        kind,
        node.name,
        node.parent,
        node.place,
        node.content,
        strings(&node.past),
        node.made,
        node.mtime,
        node.exec,
        blob.as_ref().map(|b| &b.file),
        blob.as_ref().map(|b| b.hash),
        blob.as_ref().map(|b| b.size as i64),
        spot.parent,
        spot.name,
        spot.stat.ino as i64,
        spot.stat.size as i64,
        spot.stat.mtime,
        spot.stat.ctime,
        spot.seen,
        mine,
        again,
        confirmed,
        sent_at,
        fixes.0,
        fixes.1,
    ])?;
    Ok(())
}

pub(crate) fn remove(db: &Connection, space: i64, id: &str) -> Result<()> {
    db.prepare_cached("DELETE FROM rows WHERE space = ? AND id = ?")?.execute(params![space, id])?;
    Ok(())
}

/// 件数から、先に用意する行の数を決める。件数がおかしくても大きく取りすぎないように、上限を置く。超えた分は、読みながら伸ばす
fn room(count: i64) -> usize {
    const MOST: usize = 100_000;
    usize::try_from(count).map_or(0, |n| n.min(MOST))
}

pub(crate) fn read(db: &Connection, space: i64) -> Result<Rows> {
    let mut stmt = db.prepare_cached(
        "SELECT id, kind, name, parent, place, content, past, made, mtime, exec, blob_file, blob_hash, blob_size,
            spot_parent, spot_name, ino, size, spot_mtime, ctime, seen, mine, again, confirmed, sent_at, fixes, fixes_at
         FROM rows WHERE space = ?",
    )?;
    // 先に数えて、配列を1回で用意する。伸ばしながら集めると、伸ばす間は古い場所と新しい場所が並び、余りも残る。
    // 件数は大きさの見当だけに使い、読む行は次の文が決める
    let count: i64 = db.prepare_cached("SELECT count(*) FROM rows WHERE space = ?")?.query_row([space], |r| r.get(0))?;
    let mut found = stmt.query([space])?;
    let mut out = Vec::with_capacity(room(count));
    while let Some(r) = found.next()? {
        let kind = match r.get::<_, i64>(1)? {
            0 => Kind::Dir,
            1 => Kind::File,
            _ => return Err(Error::Corrupt),
        };
        let node = Node {
            kind,
            name: r.get(2)?,
            parent: r.get(3)?,
            place: r.get(4)?,
            content: r.get(5)?,
            past: read_strings(&r.get::<_, Vec<u8>>(6)?)?,
            made: r.get(7)?,
            mtime: r.get(8)?,
            exec: flag(r.get(9)?)?,
        };
        let blob = match (r.get::<_, Option<String>>(10)?, r.get::<_, Option<Vec<u8>>>(11)?, r.get::<_, Option<i64>>(12)?) {
            (Some(file), Some(sum), Some(size)) => Some(Blob { file, hash: hash(sum)?, size: size as u64 }),
            (None, None, None) => None,
            _ => return Err(Error::Corrupt),
        };
        let stat = Stat { ino: r.get::<_, i64>(15)? as u64, size: r.get::<_, i64>(16)? as u64, mtime: r.get(17)?, ctime: r.get(18)? };
        let row = Row {
            node,
            blob,
            spot: Spot { parent: r.get(13)?, name: r.get(14)?, stat, seen: r.get(19)? },
            mine: flag(r.get(20)?)?,
            again: flag(r.get(21)?)?,
            confirmed: flag(r.get(22)?)?,
            sent_at: r.get(23)?,
            fixes: (r.get(24)?, r.get(25)?),
        };
        out.push((r.get(0)?, row));
    }
    // まとめて作ると、節が詰まる。1件ずつ順に足すと半分しか埋まらず、件の数だけ余分に持つ
    Ok(out.into_iter().collect())
}

pub(crate) fn put_old(db: &Connection, space: i64, left: &Left) -> Result<()> {
    let Left { old, id, at, was, restore } = left;
    db.prepare_cached(
        "INSERT OR REPLACE INTO olds (space, name, hash, ino, size, mtime, ctime, id, at, was, restore) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?
    .execute(params![space, old.name, old.hash, old.stat.ino as i64, old.stat.size as i64, old.stat.mtime, old.stat.ctime, id, at, was, restore])?;
    Ok(())
}

pub(crate) fn olds(db: &Connection, space: i64) -> Result<Vec<Left>> {
    let mut stmt =
        db.prepare_cached("SELECT name, hash, ino, size, mtime, ctime, id, at, was, restore FROM olds WHERE space = ? ORDER BY at, name")?;
    let mut found = stmt.query([space])?;
    let mut out = Vec::new();
    while let Some(r) = found.next()? {
        let stat = Stat { ino: r.get::<_, i64>(2)? as u64, size: r.get::<_, i64>(3)? as u64, mtime: r.get(4)?, ctime: r.get(5)? };
        let old = Old { name: r.get(0)?, hash: r.get::<_, Option<Vec<u8>>>(1)?.map(hash).transpose()?, stat };
        out.push(Left { old, id: r.get(6)?, at: r.get(7)?, was: r.get(8)?, restore: r.get(9)? });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::room;

    #[test]
    fn room_stays_within_bounds() {
        for (count, want) in [(i64::MIN, 0), (-1, 0), (0, 0), (10_000, 10_000), (100_001, 100_000), (i64::MAX, 100_000)] {
            assert_eq!(room(count), want, "{count}");
        }
    }
}

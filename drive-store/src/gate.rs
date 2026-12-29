//! 質問の状態。何千もの件が入るので、書くのは、前に残したものと違う行だけ。
//! `WHERE ... IS NOT excluded...` が当てはまらない行と、残っている行は、ディスクに書き直されない

use std::collections::{BTreeMap, BTreeSet};

use eisdrive::Id;
use eisdrive::gate::{Answer, Gate, Question, Topic};
use rusqlite::{Connection, params};

use crate::codec::{read_strings, strings};
use crate::error::{Error, Result};

const TOPICS: [Topic; 3] = [Topic::DeletedHere, Topic::DeletedThere, Topic::ChangedHere];

fn code(topic: Topic) -> i64 {
    match topic {
        Topic::DeletedHere => 0,
        Topic::DeletedThere => 1,
        Topic::ChangedHere => 2,
    }
}

fn topic(code: i64) -> Result<Topic> {
    usize::try_from(code).ok().and_then(|i| TOPICS.get(i).copied()).ok_or(Error::Corrupt)
}

/// `table` の `(topic, id)` の行のうち、`keep` にないものを消す
fn prune(db: &Connection, table: &str, space: i64, keep: impl Fn(Topic, &Id) -> bool) -> Result<()> {
    let mut gone = Vec::new();
    let mut stmt = db.prepare_cached(&format!("SELECT topic, id FROM {table} WHERE space = ?"))?;
    let mut found = stmt.query([space])?;
    while let Some(r) = found.next()? {
        let (t, id) = (r.get::<_, i64>(0)?, r.get::<_, Id>(1)?);
        if !keep(topic(t)?, &id) {
            gone.push((t, id));
        }
    }
    let mut delete = db.prepare_cached(&format!("DELETE FROM {table} WHERE space = ? AND topic = ? AND id = ?"))?;
    for (t, id) in gone {
        delete.execute(params![space, t, id])?;
    }
    Ok(())
}

/// 答えは番号で受けるので、番号が重なると、別の質問の「消してよい」になりうる。使う側が約束を破ったときの歯止め
fn check(db: &Connection, space: i64, gate: &Gate) -> Result<()> {
    // u64 のビットをそのまま入れているので、大きいほうは SQL で選ばない
    let mut used = 0;
    let mut stmt = db.prepare_cached("SELECT last FROM spaces")?;
    for last in stmt.query_map([], |r| r.get::<_, i64>(0))? {
        used = used.max(last? as u64);
    }
    let mut stmt = db.prepare_cached("SELECT topic, no FROM questions WHERE space = ?")?;
    let stored = stmt
        .query_map([space], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u64)))?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    let mut numbers = BTreeSet::new();
    for (t, q) in &gate.questions {
        let new = stored.get(&code(*t)) != Some(&q.no);
        if *t != q.topic || q.no > gate.last || !numbers.insert(q.no) || new && q.no <= used || i64::try_from(q.files).is_err() {
            return Err(Error::Gate);
        }
    }
    Ok(())
}

pub(crate) fn write(db: &Connection, space: i64, gate: &Gate) -> Result<()> {
    check(db, space, gate)?;
    let Gate { questions, answers, passed, since, last, holding, owed } = gate;
    let stored: i64 = db.query_row("SELECT last FROM spaces WHERE space = ?", [space], |r| r.get(0))?;
    // 番号は戻さない
    let last = (*last).max(stored as u64);
    db.prepare_cached("UPDATE spaces SET last = ?2, holding = ?3 WHERE space = ?1 AND (last IS NOT ?2 OR holding IS NOT ?3)")?
        .execute(params![space, last as i64, holding])?;

    for t in TOPICS.iter().filter(|t| !questions.contains_key(t)) {
        db.prepare_cached("DELETE FROM questions WHERE space = ? AND topic = ?")?.execute([space, code(*t)])?;
    }
    for (t, q) in questions {
        let t = code(*t);
        db.prepare_cached(
            "INSERT INTO questions (space, topic, no, at, files, bytes, folder, examples) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET no = excluded.no, at = excluded.at, files = excluded.files, bytes = excluded.bytes,
                folder = excluded.folder, examples = excluded.examples
             WHERE (no, at, files, bytes, folder, examples) IS NOT
                (excluded.no, excluded.at, excluded.files, excluded.bytes, excluded.folder, excluded.examples)",
        )?
        .execute(params![space, t, q.no as i64, q.at, q.files as i64, q.bytes as i64, q.folder, strings(&q.examples)])?;
        let mut put = db.prepare_cached(
            "INSERT INTO question_ids (space, topic, id, mark) VALUES (?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET mark = excluded.mark WHERE mark IS NOT excluded.mark",
        )?;
        for (id, mark) in &q.ids {
            put.execute(params![space, t, id, mark])?;
        }
    }
    prune(db, "question_ids", space, |t, id| questions.get(&t).is_some_and(|q| q.ids.contains_key(id)))?;

    prune(db, "answers", space, |t, id| answers.contains_key(&(t, id.clone())))?;
    let mut put = db.prepare_cached(
        "INSERT INTO answers (space, topic, id, mark, answer) VALUES (?, ?, ?, ?, ?)
         ON CONFLICT DO UPDATE SET mark = excluded.mark, answer = excluded.answer
         WHERE (mark, answer) IS NOT (excluded.mark, excluded.answer)",
    )?;
    for ((t, id), (mark, answer)) in answers {
        let answer = match answer {
            Answer::Allow => 0,
            Answer::Restore => 1,
        };
        put.execute(params![space, code(*t), id, mark, answer])?;
    }

    prune(db, "passed", space, |t, id| passed.contains_key(&(t, id.clone())))?;
    let mut put = db.prepare_cached(
        "INSERT INTO passed (space, topic, id, at, bytes) VALUES (?, ?, ?, ?, ?)
         ON CONFLICT DO UPDATE SET at = excluded.at, bytes = excluded.bytes WHERE (at, bytes) IS NOT (excluded.at, excluded.bytes)",
    )?;
    for ((t, id), (at, bytes)) in passed {
        put.execute(params![space, code(*t), id, at, *bytes as i64])?;
    }

    prune(db, "since", space, |t, id| since.contains_key(&(t, id.clone())))?;
    let mut put = db.prepare_cached(
        "INSERT INTO since (space, topic, id, at) VALUES (?, ?, ?, ?) ON CONFLICT DO UPDATE SET at = excluded.at WHERE at IS NOT excluded.at",
    )?;
    for ((t, id), at) in since {
        put.execute(params![space, code(*t), id, at])?;
    }

    let mut gone = Vec::new();
    let mut stmt = db.prepare_cached("SELECT mark FROM owed WHERE space = ?")?;
    for mark in stmt.query_map([space], |r| r.get::<_, String>(0))? {
        let mark = mark?;
        if !owed.contains(&mark) {
            gone.push(mark);
        }
    }
    for mark in gone {
        db.prepare_cached("DELETE FROM owed WHERE space = ? AND mark = ?")?.execute(params![space, mark])?;
    }
    let mut put = db.prepare_cached("INSERT OR IGNORE INTO owed (space, mark) VALUES (?, ?)")?;
    for mark in owed {
        put.execute(params![space, mark])?;
    }
    Ok(())
}

/// 1つのトランザクションの中で呼ぶ
pub(crate) fn read(db: &Connection, space: i64) -> Result<Gate> {
    let mut gate = Gate::default();
    (gate.last, gate.holding) =
        db.query_row("SELECT last, holding FROM spaces WHERE space = ?", [space], |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)))?;

    let mut stmt = db.prepare_cached("SELECT topic, no, at, files, bytes, folder, examples FROM questions WHERE space = ?")?;
    let mut found = stmt.query([space])?;
    while let Some(r) = found.next()? {
        let t = topic(r.get(0)?)?;
        let question = Question {
            no: r.get::<_, i64>(1)? as u64,
            topic: t,
            at: r.get(2)?,
            ids: BTreeMap::new(),
            files: usize::try_from(r.get::<_, i64>(3)?).map_err(|_| Error::Corrupt)?,
            bytes: r.get::<_, i64>(4)? as u64,
            folder: r.get(5)?,
            examples: read_strings(&r.get::<_, Vec<u8>>(6)?)?,
        };
        gate.questions.insert(t, question);
    }

    let mut stmt = db.prepare_cached("SELECT topic, id, mark FROM question_ids WHERE space = ?")?;
    let mut found = stmt.query([space])?;
    while let Some(r) = found.next()? {
        let question = gate.questions.get_mut(&topic(r.get(0)?)?).ok_or(Error::Corrupt)?;
        question.ids.insert(r.get(1)?, r.get(2)?);
    }

    let mut stmt = db.prepare_cached("SELECT topic, id, mark, answer FROM answers WHERE space = ?")?;
    let mut found = stmt.query([space])?;
    while let Some(r) = found.next()? {
        let answer = match r.get::<_, i64>(3)? {
            0 => Answer::Allow,
            1 => Answer::Restore,
            _ => return Err(Error::Corrupt),
        };
        gate.answers.insert((topic(r.get(0)?)?, r.get(1)?), (r.get(2)?, answer));
    }

    let mut stmt = db.prepare_cached("SELECT topic, id, at, bytes FROM passed WHERE space = ?")?;
    let mut found = stmt.query([space])?;
    while let Some(r) = found.next()? {
        gate.passed.insert((topic(r.get(0)?)?, r.get(1)?), (r.get(2)?, r.get::<_, i64>(3)? as u64));
    }

    let mut stmt = db.prepare_cached("SELECT topic, id, at FROM since WHERE space = ?")?;
    let mut found = stmt.query([space])?;
    while let Some(r) = found.next()? {
        gate.since.insert((topic(r.get(0)?)?, r.get(1)?), r.get(2)?);
    }

    let mut stmt = db.prepare_cached("SELECT mark FROM owed WHERE space = ?")?;
    for mark in stmt.query_map([space], |r| r.get(0))? {
        gate.owed.insert(mark?);
    }
    Ok(gate)
}

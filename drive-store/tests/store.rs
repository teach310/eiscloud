//! 残して、開き直して、同じになる。壊れたもの、新しいもの、2つ目は断る

mod common;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use common::Temp;
use eisdrive::Hash;
use eisdrive::gate::{Answer, Gate, Limits, Question, Subject, Topic};
use eisdrive::node::{Kind, Node};
use eisdrive::off::{Off, Stage};
use eisdrive::plan::Before;
use eisdrive::state::{Blob, Row, Spot, Stat};
use eisdrive_disk::write::{Journal, Old, Record, Staged, Step};
use eisdrive_store::{Area, Change, Error, Folder, Left, Store, VERSION};
use rusqlite::Connection;
use rusqlite::config::DbConfig;

const TOPICS: [Topic; 3] = [Topic::DeletedHere, Topic::DeletedThere, Topic::ChangedHere];

/// xorshift。同じ種なら、同じ列
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn flag(&mut self) -> bool {
        self.below(2) == 0
    }
    /// 端の値を多めに
    fn u64(&mut self) -> u64 {
        match self.below(5) {
            0 => u64::MAX,
            1 => 0,
            2 => i64::MAX as u64 + 1,
            _ => self.next(),
        }
    }
    fn i64(&mut self) -> i64 {
        match self.below(5) {
            0 => i64::MIN,
            1 => i64::MAX,
            _ => self.next() as i64,
        }
    }
    /// 時刻。`Gate::weigh` が引き算をする
    fn time(&mut self) -> i64 {
        self.below(1 << 40) as i64
    }
    fn text(&mut self) -> String {
        const PARTS: [&str; 7] = ["a", "資料", "'", "\"", " ", "\0", "é"];
        (0..self.below(5)).map(|_| PARTS[self.below(PARTS.len() as u64) as usize]).collect()
    }
    fn maybe<T>(&mut self, make: impl FnOnce(&mut Rng) -> T) -> Option<T> {
        if self.flag() { Some(make(self)) } else { None }
    }
    fn hash(&mut self) -> Hash {
        let mut out = [0; 32];
        out.iter_mut().for_each(|b| *b = self.next() as u8);
        out
    }
    fn stat(&mut self) -> Stat {
        Stat { ino: self.u64(), size: self.u64(), mtime: self.i64(), ctime: self.i64() }
    }
    fn before(&mut self) -> Before {
        Before { stat: self.stat(), hash: self.maybe(Rng::hash) }
    }
    /// unix では、文字として読めない道も作る
    fn path(&mut self) -> PathBuf {
        let mut bytes = self.text().into_bytes();
        if cfg!(unix) && self.flag() {
            bytes.extend([0xff, b'/', 0x80]);
        }
        #[cfg(unix)]
        return <OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes).into();
        #[cfg(not(unix))]
        return OsString::from(String::from_utf8_lossy(&bytes).into_owned()).into();
    }
    fn staged(&mut self) -> Staged {
        Staged { name: self.text(), hash: self.hash(), stat: self.stat(), exec: self.flag() }
    }
    fn row(&mut self) -> Row {
        let kind = if self.flag() { Kind::File } else { Kind::Dir };
        let node = Node {
            kind,
            name: self.text(),
            parent: self.maybe(Rng::text),
            place: self.i64(),
            content: self.i64(),
            past: (0..self.below(9)).map(|_| self.text()).collect(),
            made: self.i64(),
            mtime: self.i64(),
            exec: self.flag(),
        };
        let blob = self.maybe(|r| Blob { file: r.text(), hash: r.hash(), size: r.u64() });
        let spot = Spot { parent: self.maybe(Rng::text), name: self.text(), stat: self.stat(), seen: self.i64() };
        Row {
            node,
            blob,
            spot,
            mine: self.flag(),
            again: self.flag(),
            confirmed: self.flag(),
            sent_at: self.i64(),
            fixes: (self.next() as u8, self.i64()),
        }
    }
    /// `n` 番目は、この形にする
    fn step(&mut self, n: u64) -> Step {
        match n % 10 {
            0 => Step::Place { file: self.staged(), to: self.path() },
            1 => Step::Replace { file: self.staged(), to: self.path(), before: self.before() },
            2 => Step::Move { from: self.path(), to: self.path(), before: self.before() },
            3 => Step::Swap { from: self.path(), to: self.path(), before: self.before(), other: self.before(), other_note: self.text() },
            4 => Step::Mode { to: self.path(), exec: self.flag(), before: self.before() },
            5 => Step::Restore { name: self.text(), ino: self.u64(), hash: self.maybe(Rng::hash), to: self.path() },
            6 => Step::MakeDir { to: self.path() },
            7 => Step::Trash { path: self.path(), all: (0..self.below(4)).map(|_| (self.path(), self.before())).collect() },
            8 => Step::SetAside { path: self.path(), before: self.before(), name: self.text() },
            _ => Step::Junk { path: self.path(), name: self.text() },
        }
    }
    fn id(&mut self) -> String {
        format!("id{}", self.below(30))
    }
    fn topic(&mut self) -> Topic {
        TOPICS[self.below(3) as usize]
    }
    /// 前の状態を、少し替える
    fn change(&mut self, gate: &mut Gate) {
        for _ in 0..self.below(12) {
            let key = (self.topic(), self.id());
            match self.below(13) {
                0 => {
                    let question = Question {
                        no: gate.last + 1,
                        topic: key.0,
                        at: self.i64(),
                        ids: (0..self.below(8)).map(|_| (self.id(), self.maybe(Rng::text))).collect(),
                        files: self.below(1000) as usize,
                        bytes: self.u64(),
                        examples: (0..self.below(11)).map(|_| self.text()).collect(),
                        folder: self.maybe(Rng::text),
                    };
                    gate.last += 1;
                    gate.questions.insert(key.0, question);
                }
                1 => {
                    if let Some(q) = gate.questions.get_mut(&key.0) {
                        match self.below(3) {
                            0 => drop(q.ids.remove(&key.1)),
                            1 => drop(q.ids.insert(key.1, self.maybe(Rng::text))),
                            _ => q.files += 1,
                        }
                    }
                }
                2 => drop(gate.questions.remove(&key.0)),
                3 => {
                    let answer = if self.flag() { Answer::Allow } else { Answer::Restore };
                    gate.answers.insert(key, (self.maybe(Rng::text), answer));
                }
                4 => drop(gate.answers.remove(&key)),
                5 => drop(gate.passed.insert(key, (self.time(), self.u64()))),
                6 => drop(gate.passed.remove(&key)),
                7 => drop(gate.since.insert(key, self.time())),
                8 => drop(gate.since.remove(&key)),
                9 => gate.holding = self.maybe(Rng::time),
                10 => drop(gate.owed.insert(key.1)),
                11 => drop(gate.owed.remove(&key.1)),
                _ => {
                    if let Some(q) = gate.questions.values().next() {
                        let no = q.no;
                        gate.answer(no, Answer::Allow);
                    }
                }
            }
        }
    }
    fn left(&mut self, name: &str, at: i64) -> Left {
        let old = Old { name: name.into(), hash: self.maybe(Rng::hash), stat: self.stat() };
        Left { old, id: self.maybe(Rng::text), at, was: self.text(), restore: self.below(2) == 0 }
    }
}

fn open(temp: &Temp) -> Store {
    Store::open(temp.path()).unwrap()
}

fn raw(temp: &Temp) -> Connection {
    Connection::open(temp.join("drive.db")).unwrap()
}

fn gate_with_question(no: u64) -> Gate {
    let mut gate = Gate { last: no, ..Gate::default() };
    let question = Question {
        no,
        topic: Topic::DeletedHere,
        at: 1,
        ids: BTreeMap::from([("a".into(), None), ("b".into(), Some("m".into()))]),
        files: 2,
        bytes: 3,
        examples: vec!["x".into()],
        folder: None,
    };
    gate.questions.insert(Topic::DeletedHere, question);
    gate
}

#[test]
fn everything_comes_back_after_reopening() {
    let temp = Temp::new();
    let mut rng = Rng(7);
    let rows: Vec<(String, Row)> = (0..200).map(|i| (format!("row{i}"), rng.row())).collect();
    let olds: Vec<Left> = (0..20).map(|i| rng.left(&format!("old{i:02}"), i)).collect();
    let mut gate = Gate { last: u64::MAX - 1000, ..Gate::default() };
    for _ in 0..20 {
        rng.change(&mut gate);
    }
    let edge = (Topic::ChangedHere, "edge".to_string());
    gate.passed.insert(edge.clone(), (i64::MIN, u64::MAX));
    gate.since.insert(edge, i64::MAX);
    gate.holding = Some(i64::MIN);
    let store = open(&temp);
    let space = store.space(Area::Mine);
    assert_eq!((space.folder().unwrap(), space.known().unwrap()), (None, None));
    assert_eq!(space.gate().unwrap(), Gate::default());
    let folder = space.adopt(u64::MAX, i64::MAX as u64 + 1, u64::MAX - 1).unwrap();
    assert!(!space.known().unwrap().unwrap().rows);
    space.apply(&Change { put: &rows, gate: Some(&gate), old: &olds, ..Change::default() }).unwrap();
    let mut journal = space.journal();
    let records: Vec<(u64, Record)> = (0..64)
        .map(|n| {
            let record = Record { note: rng.text(), step: rng.step(n) };
            (journal.put(&record).unwrap(), record)
        })
        .collect();
    assert_eq!((space.advance().unwrap(), space.advance().unwrap()), (1, 2));
    drop(store);

    let store = open(&temp);
    let space = store.space(Area::Mine);
    assert_eq!(space.rows().unwrap(), rows.into_iter().collect());
    assert_eq!(space.gate().unwrap(), gate);
    assert_eq!(space.olds().unwrap(), olds);
    assert_eq!(space.journal().open().unwrap(), records);
    let known = space.known().unwrap().unwrap();
    assert_eq!((known.device, known.ino, known.mark, known.rows), (u64::MAX, i64::MAX as u64 + 1, (folder.terminal, 2), true));
    // 端末の番号は変えない
    assert_eq!(space.adopt(1, 2, 3).unwrap().terminal, u64::MAX - 1);
}

#[test]
fn empty_lists_stay_empty() {
    let temp = Temp::new();
    let mut row = Rng(3).row();
    row.node.past.clear();
    row.blob = None;
    let mut gate = gate_with_question(1);
    let question = gate.questions.get_mut(&Topic::DeletedHere).unwrap();
    question.ids.clear();
    question.examples.clear();
    let store = open(&temp);
    let space = store.space(Area::Mine);
    let rows = [("a".to_string(), row)];
    space.apply(&Change { put: &rows, gate: Some(&gate), ..Change::default() }).unwrap();
    let record = Record { note: String::new(), step: Step::Trash { path: PathBuf::new(), all: Vec::new() } };
    let no = space.journal().put(&record).unwrap();
    assert_eq!((space.rows().unwrap(), space.gate().unwrap()), (rows.into_iter().collect(), gate));
    assert_eq!(space.journal().open().unwrap(), [(no, record)]);
}

/// 違う行だけを書いても、全部を書いたのと同じになる
#[test]
fn a_gate_changed_many_times_reads_back_the_same() {
    let temp = Temp::new();
    let mut rng = Rng(11);
    let store = open(&temp);
    let space = store.space(Area::Family);
    let mut gate = Gate::default();
    for turn in 0..400 {
        rng.change(&mut gate);
        if turn % 7 == 0 {
            let subjects: Vec<Subject> = (0..rng.below(20))
                .map(|i| Subject {
                    id: format!("id{i}"),
                    mark: rng.maybe(|r| r.below(3).to_string()),
                    agreed: rng.below(10) == 0,
                    must: rng.below(10) == 0,
                    file: rng.flag(),
                    bytes: rng.below(100),
                    path: format!("d/{i}"),
                })
                .collect();
            let topic = rng.topic();
            gate.weigh(topic, turn, &Limits::default(), &subjects, 20);
        }
        space.apply(&Change { gate: Some(&gate), ..Change::default() }).unwrap();
        assert_eq!(space.gate().unwrap(), gate, "{turn} 回目");
    }
}

#[test]
fn a_failed_change_leaves_nothing() {
    let temp = Temp::new();
    let mut rng = Rng(5);
    let store = open(&temp);
    let space = store.space(Area::Mine);
    let rows = [("a".to_string(), rng.row())];
    let olds = [rng.left("o", 1)];
    let gate = gate_with_question(1);
    space.apply(&Change { put: &rows, gate: Some(&gate), old: &olds, ..Change::default() }).unwrap();
    let no = space.journal().put(&Record { note: "n".into(), step: rng.step(0) }).unwrap();
    // 記録を消す所で失敗させる。そこは、まとめて書く中の、いちばんあと
    raw(&temp).execute_batch("CREATE TRIGGER stop BEFORE DELETE ON records BEGIN SELECT RAISE(ABORT, 'stop'); END").unwrap();
    let change = Change {
        remove: &["a".into()],
        put: &[("b".to_string(), rng.row())],
        gate: Some(&gate_with_question(2)),
        forget_old: &["o".into()],
        old: &[rng.left("p", 2)],
        off: &[("a".into(), Some(Stage::Removed))],
        done: &[no],
    };
    assert!(matches!(space.apply(&change), Err(Error::Db(_))));
    assert_eq!(space.rows().unwrap(), rows.into_iter().collect());
    assert_eq!(space.gate().unwrap(), gate);
    assert_eq!(space.olds().unwrap(), olds);
    assert!(space.off().unwrap().is_empty());
    assert_eq!(space.journal().open().unwrap().len(), 1);
    raw(&temp).execute_batch("DROP TRIGGER stop").unwrap();
    space.apply(&change).unwrap();
    assert!(space.rows().unwrap().contains_key("b") && space.rows().unwrap().len() == 1);
    assert_eq!(space.olds().unwrap()[0].old.name, "p");
    assert!(space.journal().open().unwrap().is_empty());
}

#[test]
fn record_numbers_are_never_reused() {
    let temp = Temp::new();
    let record = Record { note: "n".into(), step: Step::MakeDir { to: "d".into() } };
    let mut last = 0;
    for round in 0..3 {
        let store = open(&temp);
        let mut journal = store.space(if round == 1 { Area::Family } else { Area::Mine }).journal();
        for _ in 0..3 {
            let no = journal.put(&record).unwrap();
            assert!(no > last);
            last = no;
        }
        for (no, _) in journal.open().unwrap() {
            journal.done(no).unwrap();
        }
        assert!(journal.open().unwrap().is_empty());
    }
}

#[test]
fn the_two_folders_do_not_mix_and_clear_keeps_what_it_should() {
    let temp = Temp::new();
    let mut rng = Rng(9);
    let store = open(&temp);
    let (mine, family) = (store.space(Area::Mine), store.space(Area::Family));
    let rows = [("same".to_string(), rng.row())];
    let other = [("same".to_string(), rng.row())];
    let olds = [rng.left("o", 1)];
    let mut gate = gate_with_question(1);
    gate.answers.insert((Topic::DeletedHere, "a".into()), (None, Answer::Allow));
    gate.passed.insert((Topic::DeletedHere, "a".into()), (1, 2));
    gate.since.insert((Topic::DeletedHere, "a".into()), 3);
    gate.holding = Some(4);
    gate.owed.insert("v.w".into());
    let record = Record { note: "n".into(), step: rng.step(1) };
    mine.adopt(1, 2, 3).unwrap();
    family.adopt(4, 5, 6).unwrap();
    mine.apply(&Change { put: &rows, gate: Some(&gate), old: &olds, ..Change::default() }).unwrap();
    // 番号は、2つのフォルダで重ねられない
    let mut theirs = gate.clone();
    theirs.last = 2;
    theirs.questions.get_mut(&Topic::DeletedHere).unwrap().no = 2;
    family.apply(&Change { put: &other, gate: Some(&theirs), ..Change::default() }).unwrap();
    let no = mine.journal().put(&record).unwrap();
    mine.advance().unwrap();

    assert_eq!(family.rows().unwrap(), other.clone().into_iter().collect());
    assert!(family.olds().unwrap().is_empty() && family.journal().open().unwrap().is_empty());
    assert_eq!(family.folder().unwrap().unwrap().count, 0);
    // ほかのフォルダの記録は、番号が合っても消さない
    family.journal().done(no).unwrap();
    family.apply(&Change { done: &[no], remove: &["same".into()], ..Change::default() }).unwrap();
    assert_eq!(mine.journal().open().unwrap().len(), 1);
    assert_eq!(mine.rows().unwrap().len(), 1);
    family.apply(&Change { put: &other, ..Change::default() }).unwrap();

    mine.clear().unwrap();
    assert!(mine.rows().unwrap().is_empty());
    let kept = Gate { last: 1, owed: gate.owed.clone(), ..Gate::default() };
    assert_eq!(mine.gate().unwrap(), kept);
    assert_eq!(mine.olds().unwrap(), olds);
    assert_eq!(mine.journal().open().unwrap(), [(no, record)]);
    let folder = mine.folder().unwrap().unwrap();
    assert_eq!((folder.terminal, folder.count), (3, 1));
    assert_eq!(family.gate().unwrap(), theirs);
    assert_eq!(family.rows().unwrap(), other.into_iter().collect());
}

/// 片方で出した番号を、もう片方は使わない。古い `Gate` を保存しても、番号は戻らない
#[test]
fn question_numbers_do_not_overlap() {
    let temp = Temp::new();
    let store = open(&temp);
    let subjects: Vec<Subject> = (0..200)
        .map(|i| Subject { id: format!("id{i}"), mark: None, agreed: false, must: true, file: true, bytes: 1, path: format!("d/{i}") })
        .collect();
    let mut numbers = Vec::new();
    for area in [Area::Mine, Area::Family, Area::Mine, Area::Family] {
        let space = store.space(area);
        let mut gate = space.gate().unwrap();
        gate.questions.clear();
        store.number(&mut gate).unwrap();
        gate.weigh(Topic::DeletedHere, 0, &Limits::default(), &subjects, 200);
        numbers.push(gate.questions[&Topic::DeletedHere].no);
        space.apply(&Change { gate: Some(&gate), ..Change::default() }).unwrap();
    }
    assert_eq!(numbers, [1, 2, 3, 4]);
    let space = store.space(Area::Family);
    space.apply(&Change { gate: Some(&Gate::default()), ..Change::default() }).unwrap();
    space.clear().unwrap();
    assert_eq!(space.gate().unwrap().last, 4);
}

#[test]
fn a_newer_store_is_left_alone() {
    let read = |temp: &Temp, name: &str| fs::read(temp.join(name)).unwrap_or_default();
    // 新しい版が、書き戻して閉じたものと、落ちて -wal に残したもの
    for checkpointed in [true, false] {
        let temp = Temp::new();
        drop(open(&temp));
        let newer = raw(&temp);
        newer.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, !checkpointed).unwrap();
        newer.execute_batch(&format!("PRAGMA user_version = {}", VERSION + 1)).unwrap();
        drop(newer);
        let before = (read(&temp, "drive.db"), read(&temp, "drive.db-wal"));
        assert_eq!(before.1.is_empty(), checkpointed);
        assert_eq!(Store::open(temp.path()).err(), Some(Error::Newer));
        assert_eq!((read(&temp, "drive.db"), read(&temp, "drive.db-wal")), before);
    }
}

#[test]
fn a_broken_store_is_not_replaced() {
    let temp = Temp::new();
    let garbage = vec![0x5a; 8192];
    fs::write(temp.join("drive.db"), &garbage).unwrap();
    assert_eq!(Store::open(temp.path()).err(), Some(Error::Corrupt));
    assert_eq!(fs::read(temp.join("drive.db")).unwrap(), garbage);

    // 版がないのに表がある
    let temp = Temp::new();
    raw(&temp).execute_batch("CREATE TABLE something (a)").unwrap();
    assert_eq!(Store::open(temp.path()).err(), Some(Error::Corrupt));

    // 途中で切れている
    let temp = Temp::new();
    let store = open(&temp);
    let mut rng = Rng(13);
    let rows: Vec<(String, Row)> = (0..500).map(|i| (format!("row{i}"), rng.row())).collect();
    store.space(Area::Mine).apply(&Change { put: &rows, ..Change::default() }).unwrap();
    drop(store);
    let whole = fs::read(temp.join("drive.db")).unwrap();
    fs::write(temp.join("drive.db"), &whole[..whole.len() / 2]).unwrap();
    assert!(Store::open(temp.path()).is_err());
    assert_eq!(fs::read(temp.join("drive.db")).unwrap(), whole[..whole.len() / 2]);
}

#[test]
fn a_store_of_another_shape_is_refused_and_left_alone() {
    let read = |temp: &Temp, name: &str| fs::read(temp.join(name)).unwrap_or_default();
    for sql in [
        "DELETE FROM spaces WHERE space = 0",
        "DELETE FROM spaces",
        "INSERT INTO spaces (space, count, last) VALUES (2, 0, 0)",
        "CREATE TRIGGER extra AFTER INSERT ON records BEGIN DELETE FROM rows; END",
        "DROP TABLE owed",
        "DROP TABLE owed; CREATE TABLE owed (space INTEGER NOT NULL, mark TEXT NOT NULL) STRICT",
        "INSERT INTO owed (space, mark) VALUES (2, 'm')",
    ] {
        // 書き戻して閉じたものと、-wal に残ったもの
        for checkpointed in [true, false] {
            let temp = Temp::new();
            drop(open(&temp));
            let other = raw(&temp);
            other.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, !checkpointed).unwrap();
            other.execute_batch(&format!("PRAGMA foreign_keys = OFF; {sql}")).unwrap();
            drop(other);
            let before = (read(&temp, "drive.db"), read(&temp, "drive.db-wal"));
            assert_eq!(before.1.is_empty(), checkpointed, "{sql}");
            assert_eq!(Store::open(temp.path()).err(), Some(Error::Corrupt), "{sql}");
            assert_eq!((read(&temp, "drive.db"), read(&temp, "drive.db-wal")), before, "{sql}");
        }
    }
}

#[test]
fn a_gate_that_breaks_the_rules_is_not_saved() {
    let temp = Temp::new();
    let store = open(&temp);
    let (mine, family) = (store.space(Area::Mine), store.space(Area::Family));
    let saved = gate_with_question(5);
    mine.apply(&Change { gate: Some(&saved), ..Change::default() }).unwrap();
    // いまの質問に、もう1つ足した形
    let with = |no: u64, last: u64, topic: Topic| {
        let mut gate = saved.clone();
        let mut question = gate.questions[&Topic::DeletedHere].clone();
        (question.no, question.topic, gate.last) = (no, topic, last);
        gate.questions.insert(Topic::ChangedHere, question);
        gate
    };
    let mut too_many = with(6, 6, Topic::ChangedHere);
    too_many.questions.get_mut(&Topic::ChangedHere).unwrap().files = usize::MAX;
    let mut renumbered = saved.clone();
    renumbered.questions.get_mut(&Topic::DeletedHere).unwrap().no = 4;
    let row = [("a".to_string(), Rng(23).row())];
    for (what, gate) in [
        ("キーと話題が違う", with(6, 6, Topic::DeletedThere)),
        ("last より大きい", with(7, 6, Topic::ChangedHere)),
        ("Gate の中で重なる", with(5, 6, Topic::ChangedHere)),
        ("新しい質問が、出した番号", with(4, 6, Topic::ChangedHere)),
        ("入れ替わった質問が、出した番号", renumbered),
        ("件数が大きすぎる", too_many),
    ] {
        let change = Change { put: &row, gate: Some(&gate), ..Change::default() };
        assert_eq!(mine.apply(&change), Err(Error::Gate), "{what}");
        assert_eq!(mine.gate().unwrap(), saved, "{what}");
        assert!(mine.rows().unwrap().is_empty(), "{what}");
    }
    // もう片方のフォルダで出した番号
    for no in [3, 5] {
        assert_eq!(family.apply(&Change { gate: Some(&gate_with_question(no)), ..Change::default() }), Err(Error::Gate));
    }
    assert_eq!(family.gate().unwrap(), Gate { last: 0, ..Gate::default() });
    // 控えを空にしたあとの、古い Gate
    mine.clear().unwrap();
    assert_eq!(mine.apply(&Change { gate: Some(&saved), ..Change::default() }), Err(Error::Gate));
}

/// 決まりに合わない値は、その行を抜かさずに、全体をエラーにする
#[test]
fn a_bad_value_is_an_error() {
    let temp = Temp::new();
    let store = open(&temp);
    let space = store.space(Area::Mine);
    let mut rng = Rng(17);
    let mut row = rng.row();
    row.blob = Some(Blob { file: "f".into(), hash: rng.hash(), size: 1 });
    let rows = [("a".to_string(), row.clone()), ("b".to_string(), row)];
    let olds = [rng.left("o", 1)];
    space.apply(&Change { put: &rows, gate: Some(&gate_with_question(1)), old: &olds, ..Change::default() }).unwrap();
    space.journal().put(&Record { note: "n".into(), step: Step::MakeDir { to: "d".into() } }).unwrap();
    // 壊れた形を作るため、こちらの接続では外部キーを見ない
    let break_with = |sql: &str| raw(&temp).execute_batch(&format!("PRAGMA foreign_keys = OFF; {sql}")).unwrap();

    for sql in [
        "UPDATE rows SET kind = 9 WHERE id = 'b'",
        "UPDATE rows SET kind = 1, blob_hash = x'00' WHERE id = 'b'",
        "UPDATE rows SET blob_hash = NULL WHERE id = 'b'",
        "UPDATE rows SET blob_hash = zeroblob(32), mine = 2 WHERE id = 'b'",
        "UPDATE rows SET mine = 0, fixes = 256 WHERE id = 'b'",
        "UPDATE rows SET fixes = 0, past = x'ff' WHERE id = 'b'",
    ] {
        break_with(sql);
        assert_eq!(space.rows().err(), Some(Error::Corrupt), "{sql}");
    }
    // 知らない形、足りない、余る
    for sql in ["UPDATE records SET step = x'09'", "UPDATE records SET step = x'07ff'", "UPDATE records SET step = x'07000000000000000000'"]
    {
        break_with(sql);
        assert!(space.journal().open().is_err(), "{sql}");
    }
    break_with("UPDATE olds SET hash = x'00'");
    assert_eq!(space.olds().err(), Some(Error::Corrupt));
    break_with("UPDATE questions SET topic = 7; UPDATE question_ids SET topic = 7");
    assert_eq!(space.gate().err(), Some(Error::Corrupt));
}

#[test]
fn only_one_app_at_a_time() {
    let temp = Temp::new();
    let first = open(&temp);
    assert_eq!(Store::open(temp.path()).err(), Some(Error::InUse));
    drop(first);
    open(&temp);
}

const HOLD: &str = "EISDRIVE_STORE_HOLD";

/// `after_a_crash_it_opens_again` が起こす、もう1つのプロセス。開いて、書いて、落とされるのを待つ
#[test]
fn hold_the_store() {
    let Some(dir) = std::env::var_os(HOLD).map(PathBuf::from) else { return };
    let store = Store::open(&dir).unwrap();
    store.space(Area::Mine).journal().put(&Record { note: "n".into(), step: Step::MakeDir { to: "d".into() } }).unwrap();
    fs::write(dir.join("ready"), "").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(60));
}

#[test]
fn after_a_crash_it_opens_again() {
    let temp = Temp::new();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "hold_the_store"])
        .env(HOLD, temp.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !temp.join("ready").exists() {
        assert!(start.elapsed().as_secs() < 30, "開けない");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let held = Store::open(temp.path()).err();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(held, Some(Error::InUse));
    assert_eq!(open(&temp).space(Area::Mine).journal().open().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn only_the_owner_can_read() {
    use std::os::unix::fs::PermissionsExt;
    let temp = Temp::new();
    let dir = temp.join("state");
    let mode = |name: &str| fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
    let store = Store::open(&dir).unwrap();
    store.space(Area::Mine).advance().unwrap();
    assert_eq!(mode(""), 0o700);
    for name in ["drive.db", "drive.db-wal", "drive.db-shm", "drive.lock"] {
        assert_eq!(mode(name), 0o600, "{name}");
    }
    drop(store);
    // 広げられていたら、直す
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(dir.join("drive.db"), fs::Permissions::from_mode(0o644)).unwrap();
    let _store = Store::open(&dir).unwrap();
    assert_eq!((mode(""), mode("drive.db")), (0o700, 0o600));
}

/// 時間を見るだけで、合否には使わない：`cargo test -p eisdrive-store --test store -- --ignored --nocapture`
#[test]
#[ignore]
fn measure_twenty_thousand_rows() {
    let temp = Temp::new();
    let store = open(&temp);
    let space = store.space(Area::Mine);
    let mut rng = Rng(19);
    let rows: Vec<(String, Row)> = (0..20_000).map(|i| (format!("{i:032x}"), rng.row())).collect();
    let start = Instant::now();
    space.apply(&Change { put: &rows, ..Change::default() }).unwrap();
    println!("2万件を足す: {:?}", start.elapsed());
    let one = [(rows[10_000].0.clone(), rng.row())];
    let start = Instant::now();
    space.apply(&Change { put: &one, ..Change::default() }).unwrap();
    println!("1行替える: {:?}", start.elapsed());
    let start = Instant::now();
    let read = space.rows().unwrap();
    println!("全部読む: {:?}（{} 件）", start.elapsed(), read.len());
    drop(store);
    let start = Instant::now();
    let _store = open(&temp);
    println!("開き直す: {:?}、大きさ {} バイト", start.elapsed(), fs::metadata(temp.join("drive.db")).unwrap().len());
}

#[test]
fn off_folders_are_kept_for_each_folder() {
    let temp = Temp::new();
    let store = open(&temp);
    let (mine, family) = (store.space(Area::Mine), store.space(Area::Family));
    mine.adopt(1, 2, 3).unwrap();
    let put = [("a".to_string(), Some(Stage::Removed)), ("b".to_string(), Some(Stage::Removing))];
    mine.apply(&Change { off: &put, ..Change::default() }).unwrap();
    family.apply(&Change { off: &[("a".into(), Some(Stage::Removing))], ..Change::default() }).unwrap();
    drop(store);
    let store = open(&temp);
    let (mine, family) = (store.space(Area::Mine), store.space(Area::Family));
    let all = Off::from([("a".into(), Stage::Removed), ("b".into(), Stage::Removing)]);
    assert_eq!(mine.off().unwrap(), all);
    // 控えを空にしても残る
    mine.clear().unwrap();
    assert_eq!(mine.off().unwrap(), all);
    // フォルダを使い始めると、途中に戻る
    mine.adopt(4, 5, 6).unwrap();
    assert!(mine.off().unwrap().values().all(|s| *s == Stage::Removing));
    assert_eq!(mine.off().unwrap().len(), 2);
    mine.apply(&Change { off: &[("a".into(), None)], ..Change::default() }).unwrap();
    assert_eq!(mine.off().unwrap(), Off::from([("b".into(), Stage::Removing)]));
    assert_eq!(family.off().unwrap(), Off::from([("a".into(), Stage::Removing)]));
}

/// 版1の記録は、いまある行を変えずに上げる
#[test]
fn a_version_1_store_is_upgraded() {
    let temp = Temp::new();
    let old = raw(&temp);
    old.execute_batch(include_str!("../src/schema.sql")).unwrap();
    old.execute_batch(
        "PRAGMA user_version = 1;
         UPDATE spaces SET device = 1, ino = 2, terminal = 3, count = 4 WHERE space = 0;
         INSERT INTO owed (space, mark) VALUES (0, 'm')",
    )
    .unwrap();
    drop(old);
    let store = open(&temp);
    let mine = store.space(Area::Mine);
    assert_eq!(mine.folder().unwrap(), Some(Folder { device: 1, ino: 2, terminal: 3, count: 4 }));
    assert!(mine.gate().unwrap().owed.contains("m"));
    assert!(mine.off().unwrap().is_empty());
    mine.apply(&Change { off: &[("a".into(), Some(Stage::Removed))], ..Change::default() }).unwrap();
    drop(store);
    assert_eq!(open(&temp).space(Area::Mine).off().unwrap().len(), 1);
}

#[test]
fn an_unknown_stage_is_an_error() {
    let temp = Temp::new();
    let store = open(&temp);
    let space = store.space(Area::Mine);
    space.apply(&Change { off: &[("a".into(), Some(Stage::Removed))], ..Change::default() }).unwrap();
    raw(&temp).execute_batch("UPDATE offs SET stage = 2").unwrap();
    assert_eq!(space.off().err(), Some(Error::Corrupt));
}

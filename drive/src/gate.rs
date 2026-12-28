//! 止めて聞く条件。間違った大量の削除を、ほかの端末に広げない。
//!
//! 答えがあるまで、いつまでも待つ。時間がたったことを、答えの代わりにしない。

use crate::Id;
use std::collections::{BTreeMap, BTreeSet};

/// どのくらいで聞くか。数は仮の値で、設定で変えられる
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// この間に消えた分を合わせて数える
    pub window: i64,
    /// これだけ消えたら聞く
    pub files: usize,
    /// これだけ消えて、しかも全体の `1 / part` 以上なら聞く
    pub few: usize,
    pub part: usize,
    pub bytes: u64,
    /// 中身がこれだけ変わり、しかも全体の半分以上なら聞く
    pub changed: usize,
    /// 消えたのに気づいてから、送るまで待つ
    pub wait: i64,
}
impl Default for Limits {
    fn default() -> Limits {
        Limits { window: 3_600_000, files: 100, few: 10, part: 4, bytes: 5 << 30, changed: 50, wait: 30_000 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Topic {
    /// この端末のフォルダから、多く消えた
    DeletedHere,
    /// ほかの端末で、多く消えた
    DeletedThere,
    /// この端末で、多くの中身が変わった
    ChangedHere,
}

/// 画面に出す質問。ログには、種類と数だけを書く
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Question {
    pub no: u64,
    pub topic: Topic,
    pub at: i64,
    pub ids: BTreeSet<Id>,
    pub files: usize,
    pub bytes: u64,
    /// 道の例。10 まで
    pub examples: Vec<String>,
    /// いちばん多く入っているフォルダ
    pub folder: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    /// そのとおりにしてよい
    Allow,
    /// もう一方から戻す
    Restore,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Subject {
    pub id: Id,
    pub file: bool,
    pub bytes: u64,
    pub path: String,
}

/// 控えと一緒に残す。開き直しても、同じ質問を出すため
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Gate {
    pub questions: BTreeMap<Topic, Question>,
    pub answers: BTreeMap<(Topic, Id), Answer>,
    /// 聞かずに通した分（時刻、大きさ）
    pub passed: BTreeMap<(Topic, Id), (i64, u64)>,
    /// はじめて気づいた時刻
    pub since: BTreeMap<(Topic, Id), i64>,
    pub last: u64,
}

impl Gate {
    /// 質問に入っていたものだけに効く。もうない質問への答えなら false
    pub fn answer(&mut self, no: u64, answer: Answer) -> bool {
        let Some(topic) = self.questions.values().find(|q| q.no == no).map(|q| q.topic) else { return false };
        let question = self.questions.remove(&topic).expect("いま見つけた");
        self.answers.extend(question.ids.into_iter().map(|id| ((topic, id), answer)));
        true
    }
    pub fn restores(&self, topic: Topic, id: &Id) -> bool {
        self.answers.get(&(topic, id.clone())) == Some(&Answer::Restore)
    }
    /// しようとしていること全部を渡すと、してよいものを返す。`total` は、いまあるファイルの数
    pub fn weigh(&mut self, topic: Topic, now: i64, limits: &Limits, subjects: &[Subject], total: usize) -> BTreeSet<Id> {
        let current: BTreeSet<&Id> = subjects.iter().map(|s| &s.id).collect();
        // もう当てはまらないものの答えは、使い回さない
        self.answers.retain(|(t, id), _| *t != topic || current.contains(id));
        self.since.retain(|(t, id), _| *t != topic || current.contains(id));
        self.passed.retain(|(t, _), (at, _)| *t != topic || (now - *at).abs() < limits.window);
        for s in subjects {
            self.since.entry((topic, s.id.clone())).or_insert(now);
        }
        if self.questions.get(&topic).is_some_and(|q| !q.ids.iter().any(|id| current.contains(id))) {
            self.questions.remove(&topic);
        }

        let answered = |id: &Id| self.answers.contains_key(&(topic, id.clone()));
        let open: Vec<&Subject> = subjects.iter().filter(|s| !answered(&s.id)).collect();
        let before: Vec<u64> =
            self.passed.iter().filter(|((t, id), _)| *t == topic && !current.contains(id)).map(|(_, (_, bytes))| *bytes).collect();
        let files = before.len() + open.iter().filter(|s| s.file).count();
        let bytes = before.iter().sum::<u64>() + open.iter().map(|s| s.bytes).sum::<u64>();
        let total = total + if topic == Topic::ChangedHere { 0 } else { before.len() };
        let many = match topic {
            Topic::ChangedHere => files >= limits.changed && files * 2 >= total,
            _ => files >= limits.files || files >= limits.few && files * limits.part >= total || bytes >= limits.bytes,
        };
        if many && !open.is_empty() && !self.questions.contains_key(&topic) {
            self.last += 1;
            let question = ask(self.last, topic, now, &open);
            self.questions.insert(topic, question);
        }
        let asking = self.questions.contains_key(&topic);

        let wait = if topic == Topic::DeletedHere { limits.wait } else { 0 };
        let mut pass = BTreeSet::new();
        for s in subjects {
            let at = (topic, s.id.clone());
            let ok = match self.answers.get(&at) {
                Some(Answer::Allow) => true,
                Some(Answer::Restore) => false,
                // 時計が戻っても、待ちすぎない
                None => !asking && (now - self.since[&at]).abs() >= wait,
            };
            if ok {
                if s.file && !self.answers.contains_key(&at) {
                    self.passed.entry(at).or_insert((now, s.bytes));
                }
                pass.insert(s.id.clone());
            }
        }
        pass
    }
}

fn ask(no: u64, topic: Topic, at: i64, subjects: &[&Subject]) -> Question {
    let mut folders: BTreeMap<&str, usize> = BTreeMap::new();
    for s in subjects.iter().filter(|s| s.file) {
        *folders.entry(s.path.rsplit_once('/').map_or("", |(dir, _)| dir)).or_default() += 1;
    }
    Question {
        no,
        topic,
        at,
        ids: subjects.iter().map(|s| s.id.clone()).collect(),
        files: subjects.iter().filter(|s| s.file).count(),
        bytes: subjects.iter().map(|s| s.bytes).sum(),
        examples: subjects.iter().filter(|s| s.file).take(10).map(|s| s.path.clone()).collect(),
        folder: folders.into_iter().max_by_key(|(_, n)| *n).map(|(dir, _)| dir.to_string()).filter(|d| !d.is_empty()),
    }
}

/// そろえるフォルダの、いまの様子
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Root {
    /// ふつうのフォルダとしてある（リンクではない）
    pub there: bool,
    pub device: u64,
    pub ino: u64,
    /// フォルダの中の印（`.eisdrive/id`）。この端末の番号と、控えを進めた回数
    pub mark: Option<(u64, u64)>,
    /// 送るものが1つもない
    pub empty: bool,
}

/// 控えに書いてある、フォルダの様子
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Known {
    pub device: u64,
    pub ino: u64,
    pub mark: (u64, u64),
    /// 控えに、置いてあるものがある
    pub rows: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Health {
    Good,
    /// フォルダが見つからない
    Missing,
    /// 別のフォルダか、ほかのディスクに替わった
    Replaced,
    /// 控えにはあるのに、空になった
    Empty,
    /// フォルダか控えが、古い時点に戻った。控えを空とみなして、消さずに合わせ直す
    Rewound,
}

/// 見直しのはじめと、何かを消す直前に見る。`Good` と `Rewound` のほかは、送るのも書くのも止める
pub fn health(root: Root, known: Known) -> Health {
    let Some((id, count)) = root.mark.filter(|_| root.there) else {
        return if root.there { Health::Replaced } else { Health::Missing };
    };
    if id != known.mark.0 || (root.device, root.ino) != (known.device, known.ino) {
        return Health::Replaced;
    }
    // 印は、控えより先に1つ進める。間で落ちると、1つだけ進んでいる
    if count != known.mark.1 && count != known.mark.1 + 1 {
        return Health::Rewound;
    }
    if root.empty && known.rows { Health::Empty } else { Health::Good }
}

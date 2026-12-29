//! いくつかの端末の間での決まり：1台で答えたら終わり、両方を残すときの名前。

mod world;

use eisdrive::gate::{Answer, Topic};
use eisdrive::name::Os;
use eisdrive::plan::Act;
use eisdrive::state::{Sort, There};
use std::collections::BTreeSet;
use world::{Cloud, Device, Op, Rng, settle, token};

struct World {
    cloud: Cloud,
    all: Vec<Device>,
    now: i64,
    rng: Rng,
}
impl World {
    /// 同じ `count` 個のファイルを持つ端末
    fn new(devices: usize, count: u64) -> World {
        // 2026-12-29 14:03（UTC）
        let mut w = World { cloud: Cloud::default(), all: Vec::new(), now: 1_798_552_980_000, rng: Rng(1) };
        w.all.extend((0..devices).map(|_| Device::new(Os::Linux)));
        for n in 0..count {
            w.all[0].fs.add(None, &format!("{n:04}.txt"), Sort::File, token(n + 1), 0);
        }
        w.settle();
        assert!(w.all.iter().all(|d| d.fs.files.len() == count as usize && d.gate.last == 0));
        w
    }
    fn settle(&mut self) {
        settle(&mut self.all, &mut self.cloud, &mut self.now, &mut self.rng, &mut Vec::new());
    }
    /// 答えずに、何回か回す
    fn turn(&mut self, d: usize, times: usize) {
        for _ in 0..times {
            self.now += 40_000;
            self.all[d].step(&mut self.cloud, self.now, &mut self.rng);
        }
    }
    fn lose(&mut self, d: usize, from: usize, count: usize) {
        for n in from..from + count {
            let ino = self.all[d].fs.find(&format!("{n:04}.txt")).unwrap();
            self.all[d].fs.files.remove(&ino);
        }
    }
    fn write(&mut self, d: usize, n: usize, new: u64) {
        let now = self.now;
        let fs = &mut self.all[d].fs;
        let ino = fs.find(&format!("{n:04}.txt")).unwrap();
        let f = fs.files.get_mut(&ino).unwrap();
        (f.token, f.mtime, f.ctime) = (token(new), now, now);
    }
    fn allow(&mut self, d: usize, topic: Topic) -> usize {
        let q = self.all[d].gate.questions[&topic].clone();
        assert!(self.all[d].say(&mut self.cloud, q.no, Answer::Allow));
        q.ids.len()
    }
    /// 届いている答えの、印の数
    fn marks(&self, d: usize) -> Vec<usize> {
        let all = self.all[d].server();
        all.values().filter_map(|t| if let There::Consent(c, _) = t { Some(c.marks.len()) } else { None }).collect()
    }
    fn counts(&self) -> Vec<usize> {
        self.all.iter().map(|d| d.fs.files.len()).collect()
    }
}

/// 消した端末で答えれば、ほかの端末では、一度も聞かない
#[test]
fn an_answer_where_it_was_deleted() {
    let mut w = World::new(3, 40);
    w.lose(0, 0, 20);
    w.turn(0, 2);
    // 答えるまでの間に、もう5つ消えた。画面に出した数にしか、答えは効かない
    let q = w.all[0].gate.questions[&Topic::DeletedHere].clone();
    w.lose(0, 20, 5);
    w.turn(0, 1);
    assert_eq!(w.all[0].gate.questions[&Topic::DeletedHere], q);
    assert_eq!((w.allow(0, Topic::DeletedHere), q.files), (20, 20));
    w.turn(0, 3);
    assert_eq!(w.marks(0), [20], "画面に出した数と、答えに入れた数");
    for d in [1, 2] {
        w.turn(d, 4);
        assert_eq!((w.all[d].gate.last, w.all[d].bin.len()), (0, 25), "残りの5つは、聞く数より少ない");
    }
    assert_eq!(w.counts(), [15; 3]);
}

/// ほかの端末で消えたことに1台が答えれば、もう聞いている端末の質問も閉じる
#[test]
fn an_answer_where_it_was_noticed() {
    let mut w = World::new(3, 40);
    (w.all[0].settings.limits.files, w.all[0].settings.limits.few) = (1000, 1000);
    w.lose(0, 0, 20);
    w.turn(0, 3);
    for d in [1, 2] {
        w.turn(d, 1);
        assert!(w.all[d].gate.questions.is_empty() && w.all[d].bin.is_empty(), "すぐには聞かず、消しもしない");
        w.turn(d, 3);
        assert_eq!(w.all[d].gate.questions[&Topic::DeletedThere].files, 20);
    }
    let old = w.all[2].gate.questions[&Topic::DeletedThere].no;
    assert_eq!(w.allow(1, Topic::DeletedThere), 20);
    w.turn(1, 2);
    assert_eq!(w.marks(1), [20]);
    w.turn(2, 1);
    assert!(w.all[2].gate.questions.is_empty() && !w.all[2].say(&mut w.cloud, old, Answer::Restore));
    assert_eq!(w.counts(), [20; 3]);
    // 「戻す」は、伝えない。件が戻るので、ほかの質問も閉じる
    let mut w = World::new(3, 40);
    (w.all[0].settings.limits.files, w.all[0].settings.limits.few) = (1000, 1000);
    w.lose(0, 0, 20);
    w.turn(0, 3);
    for d in [1, 2] {
        w.turn(d, 4);
    }
    let no = w.all[1].gate.questions[&Topic::DeletedThere].no;
    w.all[1].say(&mut w.cloud, no, Answer::Restore);
    w.turn(1, 2);
    w.turn(2, 2);
    assert!(w.all[2].gate.questions.is_empty() && w.marks(1).is_empty());
    w.turn(0, 2);
    assert_eq!(w.counts(), [40; 3]);
}

/// 答えが断られたり、一部だけ届いたりしたら、届いていない分を聞く
#[test]
fn an_answer_that_did_not_arrive() {
    let most = eisdrive::consent::MOST;
    for (lost, asks) in [(vec![], 0), (vec![0], most), (vec![1], 100), (vec![0, 1], most + 100)] {
        let mut w = World::new(2, most as u64 + 300);
        w.lose(0, 0, most + 100);
        w.turn(0, 2);
        w.allow(0, Topic::DeletedHere);
        w.now += 40_000;
        let now = w.now;
        // 同期の部品に渡すところまで
        let (plan, inos, scan) = w.all[0].think(now, &mut w.rng);
        let first = plan.acts.iter().position(|a| matches!(a, Act::Delete { .. })).unwrap();
        let last = plan.acts.iter().rposition(|a| matches!(a, Act::Agree { .. })).unwrap();
        assert!(last < first, "答えを先に送る");
        w.all[0].act(&plan, &inos, &scan, &mut w.cloud, now, None);
        let mut n = 0;
        w.all[0].queue.retain(|op| {
            let agree = matches!(op, Op::Put(..));
            n += usize::from(agree);
            !(agree && lost.contains(&(n - 1)))
        });
        assert_eq!(n, 2, "1件に入る数で分ける");
        w.turn(0, 1);
        w.turn(1, 5);
        let q = w.all[1].gate.questions.get(&Topic::DeletedThere);
        // 印は ID の順に分けるので、どちらに入ったかは見ない。数だけを見る
        assert_eq!(q.map_or(0, |q| q.files), asks, "{lost:?}");
        assert_eq!(w.all[1].fs.files.len(), 200 + asks);
    }
    // 答えだけが届いて、消す変更が届かなければ、何も起きない
    let mut w = World::new(2, 40);
    w.lose(0, 0, 20);
    w.turn(0, 2);
    w.allow(0, Topic::DeletedHere);
    w.now += 40_000;
    let (plan, inos, scan) = w.all[0].think(w.now, &mut w.rng);
    w.all[0].act(&plan, &inos, &scan, &mut w.cloud, w.now, None);
    let queue = std::mem::take(&mut w.all[0].queue);
    w.all[0].queue = queue.into_iter().filter(|op| matches!(op, Op::Put(..))).collect();
    w.all[0].sync(&mut w.cloud, None);
    w.turn(1, 5);
    assert_eq!((w.marks(1), w.all[1].fs.files.len(), w.all[1].gate.last), (vec![20], 40, 0));
}

/// 答えがあっても、この端末で直したものは残す。前の版のままのものは、直していないと確認できればゴミ箱へ
#[test]
fn an_answer_never_removes_an_unsent_edit() {
    let mut w = World::new(3, 40);
    // 2 は、しばらくつながらない。そのあいだに、0 が1つ直した
    w.write(0, 1, 501);
    w.turn(0, 2);
    w.turn(1, 2);
    w.lose(0, 0, 20);
    w.turn(0, 2);
    w.allow(0, Topic::DeletedHere);
    w.turn(0, 2);
    // 1 は、ふつうに直した。2 は、開いたままのアプリが、時刻を変えずに書いた
    w.write(1, 2, 502);
    let ino = w.all[2].fs.find("0003.txt").unwrap();
    let was = w.all[2].fs.files[&ino].token;
    let quiet = (600..).map(token).find(|t| world::size(*t) == world::size(was)).unwrap();
    w.all[2].fs.files.get_mut(&ino).unwrap().token = quiet;
    w.settle();
    for d in &w.all {
        assert!(d.gate.last <= 1);
        let left: BTreeSet<u64> = d.fs.files.values().map(|f| f.token).collect();
        assert_eq!(left.len(), 22);
        assert!(left.contains(&token(502)) && left.contains(&quiet));
    }
    assert!(w.all[2].bin.contains(&token(2)) && !w.all[2].bin.contains(&quiet), "前の版は、ゴミ箱へ");
}

/// 2台が同じ分に、同じ名前の写しを作る。どちらも残り、全部の端末で、同じ名前に落ち着く。日時は、作った端末のもの
#[test]
fn two_copies_with_the_same_name() {
    for (offsets, names) in [
        ([0, 0], ["0000.txt", "0000（12-29 14.10 の変更）.txt", "0000（12-29 14.10 の変更） (2).txt"]),
        ([0, 9 * 3_600_000], ["0000.txt", "0000（12-29 14.10 の変更）.txt", "0000（12-29 23.10 の変更）.txt"]),
    ] {
        let mut w = World::new(3, 1);
        (w.all[1].settings.offset, w.all[2].settings.offset) = (offsets[0], offsets[1]);
        w.write(0, 0, 100);
        w.write(1, 0, 101);
        w.write(2, 0, 102);
        w.turn(0, 3);
        // 14:10
        let minute = 1_798_553_400_000;
        assert!(w.now < minute);
        // 1 と 2 は、相手を知らずに、同じ分に名前を付ける
        for d in [1, 2] {
            // 中身を読むところまで
            w.all[d].step(&mut w.cloud, minute - 1000, &mut w.rng);
        }
        let mut views = Vec::new();
        for d in [1, 2] {
            w.all[d].sync(&mut w.cloud, None);
            views.push(w.all[d].think(minute, &mut w.rng));
        }
        for (d, (plan, inos, scan)) in [1, 2].into_iter().zip(views) {
            assert!(plan.acts.iter().any(|a| matches!(a, Act::Aside { .. })), "{:?}", plan.acts);
            w.all[d].act(&plan, &inos, &scan, &mut w.cloud, minute, None);
        }
        w.now = minute;
        for _ in 0..3 {
            for d in [1, 2] {
                w.turn(d, 1);
            }
        }
        w.now += 86_400_000;
        w.settle();
        let shape = w.all[0].fs.shape();
        for d in &w.all {
            let names_here: BTreeSet<&str> = d.fs.files.values().map(|f| f.name.as_str()).collect();
            assert_eq!(names_here, BTreeSet::from(names));
            assert_eq!(d.fs.shape(), shape);
            let tokens: BTreeSet<u64> = d.fs.files.values().map(|f| f.token).collect();
            assert_eq!(tokens, BTreeSet::from([100, 101, 102].map(token)), "どの中身も残る");
        }
        // 日が変わっても、名前は付け直さない
        let writes = w.cloud.writes;
        w.now += 86_400_000;
        w.settle();
        assert_eq!(w.cloud.writes, writes);
    }
}

/// どの中身も、どこかの端末のフォルダに残っていて、全部の端末が同じ形
fn kept(w: &World, wants: &[u64], what: &str) {
    let shape = w.all[0].fs.shape();
    for d in &w.all {
        assert_eq!(d.fs.shape(), shape, "{what}");
    }
    let here: BTreeSet<u64> = w.all[0].fs.files.values().map(|f| f.token).collect();
    for t in wants {
        assert!(here.contains(&token(*t)), "{what}: #{t} がフォルダにない {here:?}");
    }
}

/// 何回直したことのあるファイルでも、互いに知らずに直したら、両方残る。写しを作り合って、終わらないこともない
#[test]
fn both_edits_stay_however_old_the_file_is() {
    for old in [0, 3, 6, 7, 8, 9, 30] {
        for (first, second) in [(1, 1), (1, 7), (1, 8), (1, 12), (12, 1), (9, 9)] {
            for third in [false, true] {
                let what = format!("前に {old} 回、先に届くほうが {first} 回、あとが {second} 回、3台目 {third}");
                let mut w = World::new(3, 1);
                for n in 0..old {
                    w.write(0, 0, 1000 + n);
                    w.turn(0, 2);
                }
                w.settle();
                // それぞれ、相手を知らずに直す。続けて直した分も、1回ずつ控えに入る
                let edits = |w: &mut World, d: usize, times: u64, from: u64| {
                    for n in 0..times {
                        w.now += 10_000;
                        w.write(d, 0, from + n);
                        for _ in 0..2 {
                            w.now += 1000;
                            let (plan, inos, scan) = w.all[d].think(w.now, &mut w.rng);
                            w.all[d].act(&plan, &inos, &scan, &mut w.cloud, w.now, None);
                        }
                    }
                    from + times - 1
                };
                let a = edits(&mut w, 0, first, 2000);
                w.turn(0, 2);
                let b = edits(&mut w, 1, second, 3000);
                let mut wants = vec![a, b];
                if third {
                    wants.push(edits(&mut w, 2, 9, 4000));
                }
                w.settle();
                kept(&w, &wants, &what);
                assert_eq!(w.counts(), [wants.len(); 3], "{what}：いらない写しがない");
                let writes = w.cloud.writes;
                w.now += 3 * 3_600_000;
                w.settle();
                assert_eq!(w.cloud.writes, writes, "{what}：もう何も書かない");
            }
        }
    }
}

/// 9回以上前の姿しか知らない端末が、名前だけを変えた。中身は、新しいほうに戻る
#[test]
fn an_old_device_does_not_bring_back_old_contents() {
    for author in [true, false] {
        let mut w = World::new(3, 1);
        for n in 0..12 {
            w.write(0, 0, 1000 + n);
            w.turn(0, 2);
        }
        w.turn(0, 2);
        w.turn(1, 3);
        let now = w.now;
        let f = w.all[2].fs.files.values_mut().next().unwrap();
        (f.name, f.ctime) = ("別の名前.txt".into(), now);
        let (plan, inos, scan) = w.all[2].think(now, &mut w.rng);
        w.all[2].act(&plan, &inos, &scan, &mut w.cloud, now, None);
        w.turn(2, 1);
        // 直した端末がもうつながらなくても、中身を持つ端末が直す
        if author {
            w.settle();
        } else {
            let gone = w.all.remove(0);
            w.settle();
            assert!(gone.fs.find("0000.txt").is_some());
        }
        kept(&w, &[1011], "中身は新しいまま");
        assert!(w.all[0].fs.find("別の名前.txt").is_some() && w.all[0].fs.files.len() == 1);
    }
}

/// 中のフォルダが、別の空のフォルダに替わった（中につないだディスクが外れたときも、こう見える）。いくつでも、聞くまで消さない
#[test]
fn a_folder_that_was_swapped_for_an_empty_one() {
    // 答え：つなぎ直す、消してよい、戻す
    for (how, left) in [("つなぎ直す", 9), ("消してよい", 0), ("戻す", 9)] {
        let mut w = World::new(2, 100);
        let now = w.now;
        let fs = &mut w.all[0].fs;
        let dir = fs.add(None, "外付け", Sort::Dir, 0, now);
        let sub = fs.add(Some(dir), "中", Sort::Dir, 0, now);
        for n in 0..9 {
            fs.add(Some(if n < 5 { dir } else { sub }), &format!("f{n}"), Sort::File, token(5000 + n), now);
        }
        w.settle();
        let before = w.all[0].fs.files.clone();
        for i in w.all[0].fs.under(dir) {
            w.all[0].fs.files.remove(&i);
        }
        let empty = w.all[0].fs.add(None, "外付け", Sort::Dir, 0, w.now);
        w.turn(0, 10);
        w.turn(1, 2);
        assert_eq!(w.all[0].gate.questions[&Topic::DeletedHere].files, 9, "{how}");
        assert_eq!(w.all[1].fs.files.len(), 111, "{how}：答えるまで、消えない");
        match how {
            "つなぎ直す" => {
                w.all[0].fs.files.remove(&empty);
                w.all[0].fs.files = before;
                w.turn(0, 2);
                assert!(w.all[0].gate.questions.is_empty());
            }
            _ => {
                let no = w.all[0].gate.questions[&Topic::DeletedHere].no;
                let answer = if how == "戻す" { Answer::Restore } else { Answer::Allow };
                w.all[0].say(&mut w.cloud, no, answer);
            }
        }
        w.settle();
        kept(&w, &[], how);
        let inside = w.all[1].fs.files.values().filter(|f| f.token >= token(5000)).count();
        assert_eq!(inside, left, "{how}");
        assert!(w.all[1].fs.find("外付け").is_some(), "{how}：フォルダは残る");
        // 決まったあとは、ふつうのフォルダに戻る
        let last = w.all[0].gate.last;
        if left == 9 {
            let ino = w.all[0].fs.find("外付け/f0").unwrap();
            w.all[0].fs.files.remove(&ino);
            w.settle();
            assert_eq!((w.all[0].gate.last, w.all[1].fs.find("外付け/f0")), (last, None));
        }
    }
}

/// 1台が直したあと、別の端末がそれを見て何回保存しても、はじめの端末に、いらない写しは出ない
#[test]
fn many_saves_leave_no_needless_copy() {
    for saves in [1, 8, 30] {
        let mut w = World::new(2, 1);
        // どちらも、前に何回も直している
        for n in 0..20 {
            w.write((n % 2) as usize, 0, 1000 + n);
            w.settle();
        }
        w.write(0, 0, 2000);
        w.settle();
        for n in 0..saves {
            w.write(1, 0, 3000 + n);
            w.turn(1, 3);
        }
        w.settle();
        kept(&w, &[3000 + saves - 1], "最後の中身");
        assert_eq!(w.counts(), [1, 1], "{saves}");
    }
}

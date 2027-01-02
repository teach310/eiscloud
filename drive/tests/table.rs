//! docs/eisdrive.md の表を、1行ずつ見る。

mod world;

use eisdrive::Id;
use eisdrive::gate::*;
use eisdrive::name::{Os, key};
use eisdrive::node::{self, Kind, Node, Order, PAST, Turn, mark, next_past, order};
use eisdrive::off::{Off, Stage};
use eisdrive::plan::*;
use eisdrive::state::*;
use eisdrive::tree::{self, LOST, Place, Why};
use std::collections::{BTreeMap, BTreeSet};
use world::{hash, settings};

const NOW: i64 = 1_800_000_000_000;

fn blob(token: u64) -> Option<Blob> {
    Some(Blob { file: format!("file-{token:016}"), hash: hash(token), size: token })
}
fn node(kind: Kind, name: &str, parent: Option<&str>) -> Node {
    let content = if kind == Kind::File { 1 } else { 0 };
    Node { kind, name: name.into(), parent: parent.map(Into::into), place: 1, content, past: vec![], made: 5, mtime: 0, exec: false }
}
fn live(node: Node, blob: Option<Blob>) -> Live {
    Live { node, blob, missing: false, ver: "7".into(), pending: false }
}

/// 3つの姿を、少しずつ作る
struct Set {
    rows: Rows,
    scan: Scan,
    server: BTreeMap<Id, There>,
    settings: Settings,
    gate: Gate,
    moving: Moving,
    off: Off,
}
impl Set {
    fn new() -> Set {
        let mut settings = settings(Os::Linux);
        (settings.limits.wait, settings.limits.hold) = (0, 0);
        Set {
            rows: Rows::new(),
            scan: vec![],
            server: BTreeMap::new(),
            settings,
            gate: Gate::default(),
            moving: Moving::default(),
            off: Off::new(),
        }
    }
    /// そろっている1件。番号は、一覧の番号と同じ
    fn synced(&mut self, id: &str, kind: Kind, up: Option<usize>, name: &str, token: u64) -> usize {
        let parent = up.map(|u| self.rows.iter().find(|(_, r)| r.spot.stat.ino == u as u64 + 1).unwrap().0.clone());
        let node = node(kind, name, parent.as_deref());
        let blob = if kind == Kind::File { blob(token) } else { None };
        let e = self.entry(up, name, if kind == Kind::File { Sort::File } else { Sort::Dir }, token);
        self.server.insert(id.into(), There::Live(Box::new(live(node.clone(), blob.clone()))));
        let spot = Spot { parent, name: name.into(), stat: self.scan[e].stat, seen: NOW - 50_000 };
        self.rows.insert(id.into(), Row { node, blob, spot, mine: false, again: false, confirmed: true, sent_at: 0, fixes: (0, 0) });
        e
    }
    fn entry(&mut self, up: Option<usize>, name: &str, sort: Sort, token: u64) -> usize {
        let stat = Stat { ino: self.scan.len() as u64 + 1, size: token, mtime: 100, ctime: 100 };
        self.scan.push(Entry {
            up,
            name: Some(name.into()),
            sort,
            stat,
            exec: (sort == Sort::File).then_some(false),
            hash: None,
            calm: true,
            locked: false,
            unread: false,
        });
        self.scan.len() - 1
    }
    fn edit(&mut self, e: usize, token: u64) {
        (self.scan[e].stat.mtime, self.scan[e].stat.ctime, self.scan[e].hash) = (200, 200, Some(hash(token)));
    }
    fn there(&mut self, id: &str) -> &mut Live {
        match self.server.get_mut(id) {
            Some(There::Live(l)) => l,
            _ => panic!("{id}"),
        }
    }
    fn plan_at(&mut self, now: i64) -> Plan {
        let input = Input {
            now,
            settings: &self.settings,
            rows: &self.rows,
            scan: &self.scan,
            server: &self.server,
            moving: &self.moving,
            off: &self.off,
        };
        let mut n = 0;
        plan(&input, &mut self.gate, &mut || {
            n += 1;
            format!("new{n}")
        })
    }
    fn plan(&mut self) -> Plan {
        self.plan_at(NOW)
    }
    fn words(&mut self) -> String {
        let plan = self.plan();
        plan.acts.iter().map(word).collect::<Vec<_>>().join(" ")
    }
}
fn word(a: &Act) -> &'static str {
    match a {
        Act::Read { .. } => "読む",
        Act::Put { .. } => "書く",
        Act::Delete { .. } => "消す",
        Act::Make { .. } => "置く",
        Act::Replace { .. } => "替える",
        Act::Move { .. } => "動かす",
        Act::Mode { .. } => "印",
        Act::Aside { .. } => "両方",
        Act::Agree { .. } => "伝える",
        Act::Trash { .. } => "ごみ箱",
        Act::Know { .. } => "知る",
        Act::Forget { .. } => "忘れる",
        Act::Remove { .. } => "外す",
    }
}
fn put(plan: &Plan) -> (&Node, &Body, &Option<Box<Row>>) {
    match plan.acts.iter().find(|a| matches!(a, Act::Put { .. })) {
        Some(Act::Put { node, body, row, .. }) => (node, body, row),
        _ => panic!("書くはず: {plan:?}"),
    }
}

/// 控えがある件：フォルダの6通りと、サーバーの9通り
#[test]
fn every_pair_of_changes() {
    let server = ["不明", "消えた", "読めない", "同じ", "直した", "動かした", "両方", "古い", "同じ直し"];
    let table = [
        ("ない", ["", "忘れる", "", "消す", "忘れる", "忘れる", "忘れる", "消す", "忘れる"]),
        ("同じ", ["", "ごみ箱", "", "", "替える", "動かす", "替える", "書く", "替える"]),
        ("直した", ["", "書く", "", "書く", "両方", "書く", "両方", "書く", "知る"]),
        ("動かした", ["", "書く", "", "書く", "書く", "動かす", "替える", "書く", "書く"]),
        ("両方", ["", "書く", "", "書く", "両方", "書く", "両方", "書く", "書く"]),
        ("見えない", ["", "", "", "", "", "", "", "", ""]),
    ];
    for (here, wants) in table {
        for (there, want) in server.iter().zip(wants) {
            let mut s = Set::new();
            let e = s.synced("x", Kind::File, None, "a.txt", 11);
            // 控えの中身は、1度直したもの
            let row = s.rows.get_mut("x").unwrap();
            (row.node.content, row.node.past) = (2, vec![mark(&hash(1))]);
            let known = row.node.clone();
            s.there("x").node = known.clone();
            match here {
                "ない" => drop(s.scan.remove(e)),
                "直した" => s.edit(e, 12),
                "動かした" => s.scan[e].name = Some("b.txt".into()),
                "両方" => {
                    s.edit(e, 12);
                    s.scan[e].name = Some("b.txt".into());
                }
                "見えない" => s.scan[e].calm = false,
                _ => {}
            }
            let next = vec![mark(&hash(11)), mark(&hash(1))];
            let l = s.there("x");
            match *there {
                "直した" => (l.blob, l.node.content, l.node.past) = (blob(13), 3, next),
                "動かした" => (l.node.name, l.node.place) = ("c.txt".into(), 2),
                "両方" => {
                    (l.blob, l.node.content, l.node.past) = (blob(13), 3, next);
                    (l.node.name, l.node.place) = ("c.txt".into(), 2);
                }
                "古い" => (l.blob, l.node.content, l.node.past) = (blob(1), 1, vec![]),
                "同じ直し" => (l.blob, l.node.content, l.node.past) = (blob(12), 3, next),
                "不明" => drop(s.server.remove("x")),
                "消えた" => drop(s.server.insert("x".into(), There::gone("g", Some("7")))),
                "読めない" => drop(s.server.insert("x".into(), There::Strange)),
                _ => {}
            }
            assert_eq!(s.words(), want, "フォルダ：{here}、サーバー：{there}");
        }
    }
}

/// 控えがない件。消すことは、決してない
#[test]
fn without_a_record_nothing_is_removed() {
    for (here, there, want) in [(0, 0, ""), (11, 0, "書く"), (0, 11, "置く"), (11, 11, "知る"), (12, 11, "両方"), (99, 11, "読む")]
    {
        let mut s = Set::new();
        if here != 0 {
            let e = s.entry(None, "a.txt", Sort::File, here);
            s.scan[e].hash = (here != 99).then(|| hash(here));
        }
        if there != 0 {
            s.server.insert("x".into(), There::Live(Box::new(live(node(Kind::File, "A.txt", None), blob(there)))));
        }
        assert_eq!(s.words(), want, "{here} {there}");
    }
    // 消えた件と同じ名前でも、新しい件になる
    let mut s = Set::new();
    s.server.insert("x".into(), There::gone("g", Some("7")));
    let e = s.entry(None, "a.txt", Sort::File, 1);
    s.scan[e].hash = Some(hash(1));
    assert!(matches!(&s.plan().acts[..], [Act::Put { id, .. }] if id == "new1"));
    // フォルダは、名前が同じなら同じものとする
    let mut s = Set::new();
    s.server.insert("x".into(), There::Live(Box::new(live(node(Kind::Dir, "写真", None), None))));
    s.entry(None, "写真", Sort::Dir, 0);
    assert_eq!(s.words(), "知る");
}

/// 引き継ぐのは1件につき1つだけ。同じ名前の2つ目は、新しい件
#[test]
fn an_item_is_taken_over_once() {
    let mut s = Set::new();
    s.server.insert("x".into(), There::Live(Box::new(live(node(Kind::File, "a.txt", None), blob(11)))));
    for name in ["a.txt", "A.txt"] {
        let e = s.entry(None, name, Sort::File, 11);
        s.scan[e].hash = Some(hash(11));
    }
    let plan = s.plan();
    assert!(matches!(&plan.acts[..], [Act::Know { id: a, .. }, Act::Put { id: b, .. }] if a == "x" && b == "new1"), "{plan:?}");
}

/// 控えをなくしたあと、大文字小文字だけ違う2つ、または重なってどけられた名前があっても、
/// 同じ中身の件につなぐ。写しを作らない
#[test]
fn a_lost_record_does_not_copy_clashing_names() {
    // 2つ目の件の名前：どける前と、どけたあと
    for second in ["a.txt", "a (2).txt"] {
        for flip in [false, true] {
            let mut s = Set::new();
            for (id, name, made, token) in [("x", "A.txt", 5, 11), ("y", second, 6, 12)] {
                let mut item = node(Kind::File, name, None);
                item.made = made;
                s.server.insert(id.into(), There::Live(Box::new(live(item, blob(token)))));
            }
            let mut files = [("A.txt", 11), ("a.txt", 12)];
            if flip {
                files.reverse();
            }
            for (name, token) in files {
                let e = s.entry(None, name, Sort::File, token);
                s.scan[e].hash = Some(hash(token));
            }
            let plan = s.plan();
            let mut known = Vec::new();
            for act in &plan.acts {
                match act {
                    Act::Know { id, row } => known.push((id.as_str(), row.spot.name.as_str())),
                    // どける前は、名前を変えて書くだけ
                    Act::Put { id, node, .. } => assert_eq!((id.as_str(), node.name.as_str()), ("y", "a (2).txt"), "{plan:?}"),
                    _ => panic!("{second} {flip}: {plan:?}"),
                }
            }
            known.sort();
            assert_eq!(known, [("x", "A.txt"), ("y", "a.txt")], "{second} {flip}");
        }
    }
}

/// 中のフォルダも同じ。どけるのを待っているフォルダと、その中のファイル
#[test]
fn a_lost_record_does_not_copy_clashing_folders() {
    for second in ["a", "a (2)"] {
        let mut s = Set::new();
        for (id, name, made) in [("x", "A", 5), ("y", second, 6)] {
            let mut item = node(Kind::Dir, name, None);
            item.made = made;
            s.server.insert(id.into(), There::Live(Box::new(live(item, None))));
        }
        s.server.insert("f".into(), There::Live(Box::new(live(node(Kind::File, "b.txt", Some("y")), blob(11)))));
        s.entry(None, "A", Sort::Dir, 0);
        let dir = s.entry(None, "a", Sort::Dir, 0);
        let e = s.entry(Some(dir), "b.txt", Sort::File, 11);
        s.scan[e].hash = Some(hash(11));
        let plan = s.plan();
        let items: Vec<_> = plan.item.iter().map(|i| i.as_deref()).collect();
        assert_eq!(items, [Some("x"), Some("y"), Some("f")], "{second}: {plan:?}");
    }
}

/// 「名前 (2)」につなぐのは、元の名前の件がほかにあるときだけ。なければ、本人が変えた名前かもしれない
#[test]
fn a_numbered_name_alone_is_not_taken_over() {
    let mut s = Set::new();
    s.server.insert("x".into(), There::Live(Box::new(live(node(Kind::File, "a (2).txt", None), blob(11)))));
    let e = s.entry(None, "a.txt", Sort::File, 11);
    s.scan[e].hash = Some(hash(11));
    assert_eq!(s.words(), "書く 置く");
}

/// `items` は（件の ID、名前、入っているフォルダ、作った時刻、中身）。`files` は（名前、中身）。
/// 中身が 0 のファイルは、まだハッシュを読んでいない。つないだ（件の ID、名前）と、ほかの操作を返す
fn take_over(items: &[(&str, &str, Option<&str>, i64, u64)], files: &[(&str, u64)]) -> (Vec<(String, String)>, Plan) {
    let mut s = Set::new();
    for &(id, name, parent, made, token) in items {
        let mut item = node(Kind::File, name, parent);
        item.made = made;
        s.server.insert(id.into(), There::Live(Box::new(live(item, blob(token)))));
    }
    for &(name, token) in files {
        let e = s.entry(None, name, Sort::File, token);
        s.scan[e].hash = (token != 0).then(|| hash(token));
    }
    let plan = s.plan();
    let mut known: Vec<_> = plan
        .acts
        .iter()
        .filter_map(|a| match a {
            Act::Know { id, row } => Some((id.to_string(), row.spot.name.clone())),
            _ => None,
        })
        .collect();
    known.sort();
    (known, plan)
}

fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
    of.iter().map(|&(id, name)| (id.into(), name.into())).collect()
}

/// 同じ字の名前でつながる件は、ゆるい名前のファイルが先に取らない。中身が同じでも、まだ読んでいなくても
#[test]
fn an_exact_name_comes_first() {
    let items = [("x", "A.txt", None, 5, 11), ("y", "a (2).txt", None, 6, 12)];
    // 名前の順では a (2).txt より a.TXT、a.txt があとでも先でも同じ
    let (known, _) = take_over(&items, &[("A.txt", 11), ("a (2).txt", 12), ("a.txt", 12)]);
    assert_eq!(known, pairs(&[("x", "A.txt"), ("y", "a (2).txt")]));
    let (known, _) = take_over(&items, &[("A.txt", 11), ("a (2).txt", 0), ("a.txt", 12)]);
    assert_eq!(known, pairs(&[("x", "A.txt")]));
}

/// わざと作った写し（同じ中身の a.txt と a (2).txt）は、2つのまま、名前も変わらない
#[test]
fn a_copy_of_my_own_stays_two() {
    let items = [("x", "a.txt", None, 5, 11), ("y", "a (2).txt", None, 6, 11)];
    for files in [[("a.txt", 11), ("a (2).txt", 11)], [("a (2).txt", 11), ("a.txt", 11)]] {
        let (known, plan) = take_over(&items, &files);
        assert_eq!(known, pairs(&[("x", "a.txt"), ("y", "a (2).txt")]));
        assert_eq!(plan.acts.len(), 2, "{plan:?}");
    }
}

/// 消した件と、ほかのフォルダの件には、ゆるい名前でつながない
#[test]
fn near_names_reach_only_live_items_in_the_same_folder() {
    // ほかのフォルダ
    let mut s = Set::new();
    s.server.insert("d".into(), There::Live(Box::new(live(node(Kind::Dir, "sub", None), None))));
    s.server.insert("x".into(), There::Live(Box::new(live(node(Kind::File, "A.txt", Some("d")), blob(11)))));
    s.server.insert("y".into(), There::Live(Box::new(live(node(Kind::File, "a (2).txt", Some("d")), blob(11)))));
    let e = s.entry(None, "a.txt", Sort::File, 11);
    s.scan[e].hash = Some(hash(11));
    let plan = s.plan();
    assert!(!plan.acts.iter().any(|a| matches!(a, Act::Know { .. })), "{plan:?}");

    // 消した件。元の名前の件が消えていれば、「名前 (2)」にもつながない
    for gone in ["x", "y"] {
        let mut s = Set::new();
        for (id, name) in [("x", "A.txt"), ("y", "a (2).txt")] {
            let item = node(Kind::File, name, None);
            let there =
                if id == gone { There::Gone(None) } else { There::Live(Box::new(live(item, blob(if id == "x" { 12 } else { 11 })))) };
            s.server.insert(id.into(), there);
        }
        let e = s.entry(None, "a.txt", Sort::File, 11);
        s.scan[e].hash = Some(hash(11));
        let plan = s.plan();
        assert!(!plan.acts.iter().any(|a| matches!(a, Act::Know { .. })), "{gone}: {plan:?}");
    }
}

/// 親が決まらない件（親の形が読めない、親のフォルダが消えた）は、最上位のファイルにつながない
#[test]
fn an_item_without_a_folder_is_not_taken_over() {
    for strange in [true, false] {
        // 件は（名前、親があるか、作った時刻、中身）。つないだ件の ID を返す
        let linked = |items: &[(&str, bool, i64, u64)]| {
            let mut s = Set::new();
            let parent = if strange { There::Strange } else { There::Gone(None) };
            s.server.insert("p".into(), parent);
            for (i, &(name, orphan, made, token)) in items.iter().enumerate() {
                let mut item = node(Kind::File, name, orphan.then_some("p"));
                item.made = made;
                s.server.insert(format!("x{i}"), There::Live(Box::new(live(item, blob(token)))));
            }
            let e = s.entry(None, "a.txt", Sort::File, 11);
            s.scan[e].hash = Some(hash(11));
            let plan = s.plan();
            let ids = plan.acts.iter().filter_map(|a| match a {
                Act::Know { id, .. } => Some(id.to_string()),
                _ => None,
            });
            ids.collect::<Vec<_>>()
        };
        assert!(linked(&[("a.txt", true, 5, 11)]).is_empty(), "{strange}");
        assert!(linked(&[("a.txt", false, 5, 12), ("a (2).txt", true, 6, 11)]).is_empty(), "{strange}");
        // 古いほうが、親の決まらない件でも、最上位の件につなぐ
        assert_eq!(linked(&[("a.txt", true, 5, 11), ("a.txt", false, 6, 11)]), ["x1"], "{strange}");
    }
}

/// 前の段でつないだファイルの名前は、「名前 (2)」の段では守らない
#[test]
fn a_linked_file_no_longer_holds_its_name() {
    let items = [("z", "b.txt", None, 4, 19), ("x", "B (2).txt", None, 5, 11), ("y", "b (2).txt", None, 6, 12)];
    let (known, _) = take_over(&items, &[("b (2).txt", 11), ("b.txt", 12)]);
    assert_eq!(known, pairs(&[("x", "b (2).txt"), ("y", "b.txt")]));
}

/// 候補が2つ以上でも、ファイルが2つ以上でも、並び順で答えが変わらない
#[test]
fn taking_over_does_not_depend_on_order() {
    for _ in 0..20 {
        // 候補が2つ：古いものにつなぐ
        let items = [("x", "A.txt", None, 5, 11), ("z", "a (3).txt", None, 7, 12), ("y", "a (2).txt", None, 6, 12)];
        let (known, _) = take_over(&items, &[("A.txt", 11), ("a.txt", 12)]);
        assert_eq!(known, pairs(&[("x", "A.txt"), ("y", "a.txt")]));
    }
    // ファイルが2つ：名前の順で先のもの
    let items = [("x", "A.txt", None, 5, 11), ("y", "a (2).txt", None, 6, 12)];
    for files in [[("a.TXT", 12), ("a.txt", 12)], [("a.txt", 12), ("a.TXT", 12)]] {
        let (known, _) = take_over(&items, &files);
        assert_eq!(known, pairs(&[("y", "a.TXT")]));
    }
}

/// サーバーの名前のところに、中身の違うファイルがあるときは、そこへ動かす形でつながない
#[test]
fn a_near_name_is_not_moved_onto_another_file() {
    let items = [("x", "A.txt", None, 5, 11), ("y", "a (2).txt", None, 6, 12)];
    let (known, plan) = take_over(&items, &[("A.txt", 11), ("a (2).txt", 13), ("a.txt", 12)]);
    assert_eq!(known, pairs(&[("x", "A.txt")]));
    assert!(!plan.acts.iter().any(|a| matches!(a, Act::Move { .. } | Act::Replace { .. })), "{plan:?}");
}

/// 3つがほとんど同じでも、することがある件
#[test]
fn small_differences_are_not_skipped() {
    // 時刻も大きさも同じまま、中身だけが違う
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a.txt", 11);
    s.scan[e].hash = Some(hash(12));
    assert_eq!(s.words(), "書く");

    // 名前の字の組み立て方（NFC と NFD）だけが違う。控えの名前を直す
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "\u{304c}.txt", 11);
    s.scan[e].name = Some("\u{304b}\u{3099}.txt".into());
    let plan = s.plan();
    assert!(matches!(&plan.acts[..], [Act::Know { row, .. }] if Some(&row.spot.name) == s.scan[e].name.as_ref()), "{plan:?}");

    // 見た時刻が、ファイルの時刻に近すぎた。見た時刻を書き直す
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a.txt", 11);
    (s.scan[e].stat.ctime, s.scan[e].hash) = (NOW - 1000, Some(hash(11)));
    let row = s.rows.get_mut("x").unwrap();
    (row.spot.stat, row.spot.seen) = (s.scan[e].stat, NOW - 500);
    let plan = s.plan();
    assert!(matches!(&plan.acts[..], [Act::Know { row, .. }] if row.spot.seen == NOW), "{plan:?}");
}

/// 直した中身が、知らない端末の名前の変更で戻らない。名前は変わったほう、中身は新しいほう
#[test]
fn a_rename_does_not_bring_back_old_content() {
    let mut s = Set::new();
    s.synced("x", Kind::File, None, "a.txt", 12);
    let row = s.rows.get_mut("x").unwrap();
    (row.node.content, row.node.past) = (2, vec![mark(&hash(11))]);
    let l = s.there("x");
    (l.node.name, l.node.place, l.blob) = ("b.txt".into(), 2, blob(11));
    let plan = s.plan();
    let (node, body, row) = put(&plan);
    assert_eq!((node.name.as_str(), node.place, node.content, node.past.len()), ("b.txt", 2, 2, 1));
    assert_eq!(*body, Body::Send(0));
    assert!(!row.as_ref().unwrap().confirmed);

    // 逆に、知らない端末が古い名前で中身を直したら、名前を直す
    let mut s = Set::new();
    s.synced("x", Kind::File, None, "b.txt", 11);
    s.rows.get_mut("x").unwrap().node.place = 2;
    let l = s.there("x");
    (l.node.name, l.blob, l.node.content, l.node.past) = ("a.txt".into(), blob(12), 2, vec![mark(&hash(11))]);
    let plan = s.plan();
    let (node, body, row) = put(&plan);
    assert_eq!((node.name.as_str(), node.place, node.content), ("b.txt", 2, 2));
    assert_eq!(*body, Body::Keep);
    // フォルダにあるのは、まだ前の中身
    assert_eq!(row.as_ref().unwrap().blob, blob(11));
}

/// 送っただけでは、届いたことにしない。届く前に、ほかの端末が前の版を消しても、直したものを残す
#[test]
fn sent_is_not_arrived() {
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a.txt", 11);
    s.edit(e, 12);
    // 送ったが、控えには前のものが残っている
    let l = s.there("x");
    (l.blob, l.node.content, l.node.past, l.pending) = (blob(12), 2, vec![mark(&hash(11))], true);
    let plan = s.plan();
    let [Act::Know { row, .. }] = &plan.acts[..] else { panic!("{plan:?}") };
    assert!(!row.confirmed && row.mine);
    s.rows.insert("x".into(), (**row).clone());
    s.server.insert("x".into(), There::gone("g", Some("7")));
    assert_eq!(s.words(), "書く");
    // 届けば、消してよい
    s.rows.get_mut("x").unwrap().confirmed = true;
    assert_eq!(s.words(), "ごみ箱");
}

/// 直し合いになったら、やめる
#[test]
fn repairs_stop() {
    let mut s = Set::new();
    s.synced("x", Kind::File, None, "a.txt", 12);
    let row = s.rows.get_mut("x").unwrap();
    (row.node.content, row.node.past) = (2, vec![mark(&hash(11))]);
    s.there("x").blob = blob(11);
    for n in 1..=4 {
        let plan = s.plan_at(NOW + n * 60_000);
        assert_eq!(plan.acts.len(), usize::from(n <= 3), "{n}");
        assert_eq!(plan.notes.contains(&Note::Fighting("x".into())), n > 3);
        if n <= 3 {
            let row = put(&plan).2.as_ref().unwrap().clone();
            s.rows.insert("x".into(), Row { confirmed: true, ..*row });
        }
    }
    assert_eq!(s.plan_at(NOW + 2 * 3_600_000).acts.len(), 1, "1時間たてば、また直す");
}

/// 両方で直したとき、残すのは直した端末だけ
#[test]
fn only_the_author_keeps_a_copy() {
    for (mine, want) in [(true, "両方"), (false, "替える")] {
        let mut s = Set::new();
        s.synced("x", Kind::File, None, "a.txt", 12);
        let row = s.rows.get_mut("x").unwrap();
        (row.node.content, row.node.past, row.mine) = (2, vec![mark(&hash(11))], mine);
        let l = s.there("x");
        (l.blob, l.node.content, l.node.past) = (blob(13), 2, vec![mark(&hash(11))]);
        // 相手のほうが、続けて何度も直していても同じ
        for content in [2, 4] {
            s.there("x").node.content = content;
            assert_eq!(s.words(), want);
        }
    }
}

#[test]
fn order_of_contents() {
    let (a, b, c) = (hash(1), hash(2), hash(3));
    let first = Turn { hash: &a, content: 1, past: &[] };
    let past_b = next_past(first, false);
    let second = Turn { hash: &b, content: 2, past: &past_b };
    let past_c = next_past(second, false);
    let third = Turn { hash: &c, content: 3, past: &past_c };
    assert_eq!(order(first, third), Order::Newer);
    assert_eq!(order(third, first), Order::Older);
    assert_eq!(order(third, third), Order::Same);
    assert_eq!(order(second, Turn { hash: &c, content: 2, past: &past_b }), Order::Apart);
    // 前にあった中身を、もう一度使って直した。昔のものと取り違えない
    let again = Turn { hash: &a, content: 3, past: &past_c };
    let other = Turn { hash: &hash(9), content: 3, past: &past_c };
    assert_eq!(order(again, other), Order::Apart);
    assert_eq!(order(second, again), Order::Newer);
    // 間が空きすぎた
    let mut far = Turn { hash: &a, content: 1, past: &[] };
    let mut keep = Vec::new();
    let hashes: Vec<_> = (100..112).map(hash).collect();
    for (h, n) in hashes.iter().zip(2..) {
        let past = next_past(Turn { past: &keep, ..far }, false);
        keep = past;
        far = Turn { hash: h, content: n, past: &[] };
    }
    assert_eq!(keep.len(), 8);
    assert_eq!(order(first, Turn { past: &keep, ..far }), Order::Unknown);
}

/// 名前の変更と移動は、フォルダごとでも1件。中身は送らない
#[test]
fn moving_a_folder_is_one_write() {
    let mut s = Set::new();
    let d = s.synced("d", Kind::Dir, None, "写真", 0);
    let e = s.synced("e", Kind::Dir, None, "去年", 0);
    for i in 0..3 {
        s.synced(&format!("f{i}"), Kind::File, Some(d), &format!("{i}.jpg"), 20 + i);
    }
    s.scan[d].name = Some("旅行".into());
    s.scan.swap(d, e);
    s.scan[1].up = Some(0);
    s.scan[2..5].iter_mut().for_each(|e| e.up = Some(1));
    let plan = s.plan();
    assert_eq!(plan.acts.len(), 1, "{plan:?}");
    let (node, body, _) = put(&plan);
    assert_eq!((node.name.as_str(), node.parent.as_deref(), node.place), ("旅行", Some("e"), 2));
    assert_eq!(*body, Body::Keep);
}

/// 同じ中身は、送り直さない
#[test]
fn copies_are_not_sent() {
    let mut s = Set::new();
    s.synced("x", Kind::File, None, "a.txt", 11);
    let e = s.entry(None, "写し.txt", Sort::File, 11);
    s.scan[e].hash = Some(hash(11));
    let plan = s.plan();
    assert_eq!(*put(&plan).1, Body::Reuse(blob(11).unwrap().file));
}

#[test]
fn telling_files_apart() {
    // 別名で書いて置き換えるアプリ。番号が替わっても、同じ件
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a.txt", 11);
    s.scan[e].stat.ino = 99;
    s.edit(e, 12);
    assert!(matches!(&s.plan().acts[..], [Act::Put { id, .. }] if id == "x"));

    // 番号の使い回し。中身が違えば、別のもの
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a.txt", 11);
    s.scan[e].name = Some("b.txt".into());
    (s.scan[e].stat.size, s.scan[e].stat.mtime) = (50, 900);
    assert_eq!(s.words(), "読む", "読むまで、消したことにしない");
    s.scan[e].hash = Some(hash(50));
    assert_eq!(s.words(), "書く 消す");

    // 別のディスクへ出して戻した。番号は違うが、中身が同じ
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a.txt", 11);
    s.scan[e].name = Some("b.txt".into());
    s.scan[e].stat.ino = 99;
    assert_eq!(s.words(), "読む", "大きさが同じものを読むまで、消したことにしない");
    s.scan[e].hash = Some(hash(11));
    let plan = s.plan();
    assert!(matches!(&plan.acts[..], [Act::Put { id, .. }] if id == "x"));

    // 時刻が見た時刻に近いものは、もう一度読む
    let mut s = Set::new();
    s.synced("x", Kind::File, None, "a.txt", 11);
    s.rows.get_mut("x").unwrap().spot.seen = 1000;
    assert_eq!(s.words(), "読む");
}

/// 別の行が、あとから同じ番号を自分のものとして記録していたら、古い行は番号でも中身でも結び付けない
#[test]
fn an_older_record_does_not_keep_the_number() {
    // `a.txt` を `c.txt` の上へ動かして送ったあと（`a.txt` の行は、消すのを待って残っている）
    let moved_over = || {
        let mut s = Set::new();
        let p = s.synced("p", Kind::File, None, "a.txt", 11);
        let q = s.synced("q", Kind::File, None, "c.txt", 12);
        let file = s.scan[p].stat;
        let row = s.rows.get_mut("q").unwrap();
        row.blob = blob(11);
        row.spot.stat = Stat { ctime: 200, ..file };
        s.there("q").blob = blob(11);
        s.scan.remove(q);
        s.scan[p].name = Some("c.txt".into());
        s.scan[p].stat.ctime = 200;
        // ほかの端末が `a.txt` を直した
        let there = s.there("p");
        (there.node.content, there.node.past, there.blob) = (2, vec![mark(&hash(11))], blob(13));
        // 本人が、そのファイルを `d` にする
        s.scan[p].name = Some("d".into());
        (s.scan[p].stat.ctime, s.scan[p].hash) = (300, Some(hash(11)));
        s
    };
    // `d` は古い `a.txt` の行のものにしない（すると、サーバーの新しい中身に替わり、前の中身がなくなる）
    fn check(plan: &Plan) {
        let touched = plan.acts.iter().any(|a| matches!(a, Act::Replace { .. } | Act::Move { .. } | Act::Trash { .. }));
        assert!(!touched, "{plan:?}");
        assert!(plan.acts.iter().any(|a| matches!(a, Act::Forget { id } if id == "p")), "{plan:?}");
    }

    let mut s = moved_over();
    let new = s.entry(None, "c.txt", Sort::File, 14);
    (s.scan[new].stat.ino, s.scan[new].hash) = (99, Some(hash(14)));
    let plan = s.plan();
    check(&plan);
    assert!(plan.acts.iter().any(|a| matches!(a, Act::Put { node, .. } if node.name == "d")), "{plan:?}");

    // `c.txt` を作らなければ、`d` は `c.txt` の件の名前の変更
    let mut s = moved_over();
    let plan = s.plan();
    check(&plan);
    assert!(plan.acts.iter().any(|a| matches!(a, Act::Put { id, node, .. } if id == "q" && node.name == "d")), "{plan:?}");

    // 番号が同じでなく、中身が同じだけの写しにも、結び付けない
    let mut s = moved_over();
    s.scan[0].stat.ino = 98;
    let new = s.entry(None, "c.txt", Sort::File, 14);
    (s.scan[new].stat.ino, s.scan[new].hash) = (99, Some(hash(14)));
    s.scan[0].stat.ino = 98;
    s.rows.get_mut("q").unwrap().spot.stat.ino = 1;
    check(&s.plan());
}

/// ハードリンクは、2つの行が同じ番号を指すのが正しい。片方の名前を変えたら、追いかける
#[test]
fn hard_links_are_still_followed() {
    // 記録した時刻が同じでも、違っても（もう片方が元の場所にあるなら）
    for later in [100, 200] {
        let mut s = Set::new();
        let a = s.synced("a", Kind::File, None, "a.txt", 11);
        let b = s.synced("b", Kind::File, None, "b.txt", 11);
        (s.scan[b].stat, s.rows.get_mut("b").unwrap().spot.stat) = (s.scan[a].stat, s.scan[a].stat);
        s.scan[b].stat.ctime = later;
        s.rows.get_mut("b").unwrap().spot.stat.ctime = later;
        s.scan[a].name = Some("z.txt".into());
        (s.scan[a].stat.ctime, s.scan[a].hash) = (300, Some(hash(11)));
        s.scan[b].stat.ctime = 300;
        s.scan[b].hash = Some(hash(11));
        let plan = s.plan();
        assert!(plan.acts.iter().any(|x| matches!(x, Act::Put { id, node, .. } if id == "a" && node.name == "z.txt")), "{plan:?}");
        assert!(!plan.acts.iter().any(|x| matches!(x, Act::Delete { .. })), "{plan:?}");
    }
}

/// ctime が同じ（粗い時刻、取れずに 0）なら、行を見た時刻で比べる
#[test]
fn with_the_same_ctime_the_row_seen_later_wins() {
    for ctime in [0, 100] {
        let mut s = Set::new();
        let p = s.synced("p", Kind::File, None, "a.txt", 11);
        let mut q = s.rows["p"].clone();
        (q.spot.name, q.spot.stat.ctime, q.spot.seen) = ("c.txt".into(), ctime, NOW - 40_000);
        s.rows.insert("q".into(), q);
        s.rows.get_mut("p").unwrap().spot.stat.ctime = ctime;
        (s.scan[p].name, s.scan[p].stat.ctime, s.scan[p].hash) = (Some("d".into()), ctime, Some(hash(11)));
        let mut other = Rows::from([("q".to_string(), s.rows["q"].clone())]);

        let seen = eisdrive::seen::find(&s.rows, &s.scan);
        assert_eq!(seen.of[&"p".to_string()], eisdrive::seen::Here::Absent);
        assert!(matches!(seen.of[&"q".to_string()], eisdrive::seen::Here::At { .. }));
        s.rows.remove("q");
        let seen = eisdrive::seen::find_beside(&s.rows, &s.scan, Some(&other));
        assert_eq!(seen.of[&"p".to_string()], eisdrive::seen::Here::Absent);
        // 見た時刻も同じなら、どちらも探す
        other.get_mut("q").unwrap().spot.seen = s.rows["p"].spot.seen;
        let seen = eisdrive::seen::find_beside(&s.rows, &s.scan, Some(&other));
        assert!(matches!(seen.of[&"p".to_string()], eisdrive::seen::Here::At { .. }));
    }
}

/// もう片方のまとまりの行が、あとから同じ番号を記録していても、同じ
#[test]
fn an_older_record_gives_way_to_the_other_group() {
    let mut s = Set::new();
    let e = s.synced("p", Kind::File, None, "a.txt", 11);
    let mut other = s.rows.clone();
    let mut q = other.remove("p").unwrap();
    q.spot.stat.ctime = 200;
    other.insert("q".into(), q);
    (s.scan[e].name, s.scan[e].stat.ctime, s.scan[e].hash) = (Some("d".into()), 300, Some(hash(11)));

    let alone = eisdrive::seen::find(&s.rows, &s.scan);
    assert!(matches!(alone.of[&"p".to_string()], eisdrive::seen::Here::At { .. }));
    let beside = eisdrive::seen::find_beside(&s.rows, &s.scan, Some(&other));
    assert_eq!(beside.of[&"p".to_string()], eisdrive::seen::Here::Absent);
}

/// 「見えない」は「消えた」ではない
/// 見た目は同じで、文字の表し方だけが違う2つ（NFC と NFD）が並んでいても、取り違えない
#[test]
fn names_that_only_look_the_same() {
    let (nfc, nfd) = ("\u{304c}.txt", "\u{304b}\u{3099}.txt");
    for flip in [false, true] {
        let mut s = Set::new();
        let (one, two) = if flip { (nfd, nfc) } else { (nfc, nfd) };
        // 件の順と、一覧の順を、逆にする
        let b = s.synced("b", Kind::File, None, one, 11);
        let a = s.synced("a", Kind::File, None, two, 12);
        for (e, token) in [(a, 12), (b, 11)] {
            s.scan[e].hash = Some(hash(token));
        }
        let seen = eisdrive::seen::find(&s.rows, &s.scan);
        assert_eq!((seen.item[a].map(String::as_str), seen.item[b].map(String::as_str)), (Some("a"), Some("b")), "{flip}");
    }
}

#[test]
fn unseen_is_not_deleted() {
    let set = || {
        let mut s = Set::new();
        let d = s.synced("d", Kind::Dir, None, "写真", 0);
        s.synced("x", Kind::File, Some(d), "a.txt", 11);
        s
    };
    let mut s = set();
    s.scan.remove(1);
    assert_eq!(s.words(), "消す");

    // 中を読めない
    let mut s = set();
    s.scan.remove(1);
    s.scan[0].unread = true;
    assert_eq!(s.words(), "");
    // リンクに替わった
    for sort in [Sort::Link, Sort::Other] {
        let mut s = set();
        s.scan.remove(1);
        s.scan[0].sort = sort;
        s.scan[0].stat.ino = 77;
        assert_eq!(s.words(), "");
    }
    // 送らない名前に変えた
    let mut s = set();
    s.scan[1].name = Some("~$a.txt".into());
    assert_eq!(s.words(), "");
    // 名前を文字として読めない
    let mut s = set();
    s.scan[1].name = None;
    assert_eq!(s.words(), "");
    // サーバーの姿から見えなくなった
    let mut s = set();
    s.server.clear();
    let plan = s.plan();
    assert!(plan.acts.is_empty());
    assert_eq!(plan.notes.len(), 2);
}

#[test]
fn things_left_alone() {
    let mut s = Set::new();
    for name in [".DS_Store", "~$a.docx", "._a"] {
        let e = s.entry(None, name, Sort::File, 11);
        s.scan[e].hash = Some(hash(11));
    }
    let dir = s.entry(None, ".Trashes", Sort::Dir, 0);
    let e = s.entry(Some(dir), "a.txt", Sort::File, 11);
    s.scan[e].hash = Some(hash(11));
    s.entry(None, "リンク", Sort::Link, 0);
    let plan = s.plan();
    assert!(plan.acts.is_empty(), "{plan:?}");
    assert_eq!(plan.notes.iter().collect::<Vec<_>>(), [&Note::NotSent(5)]);

    // 開いているファイルは、置き換えも、ゴミ箱へも、しない
    let mut s = Set::new();
    s.synced("x", Kind::File, None, "a.txt", 11);
    s.scan[0].locked = true;
    let l = s.there("x");
    (l.blob, l.node.content, l.node.past) = (blob(12), 2, vec![mark(&hash(11))]);
    assert_eq!(s.words(), "");
    s.server.insert("x".into(), There::gone("g", Some("7")));
    assert_eq!(s.words(), "");

    // 大きいファイルは、続けて送らない
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a.txt", 11);
    s.settings.large = 10;
    s.rows.get_mut("x").unwrap().sent_at = NOW - 60_000;
    s.edit(e, 12);
    assert_eq!(s.words(), "");
    assert_eq!(s.plan_at(NOW + 600_000).acts.len(), 1);
}

/// 触る直前に比べるものが、入っている
#[test]
fn acts_carry_what_must_still_be_there() {
    let mut s = Set::new();
    let d = s.synced("d", Kind::Dir, None, "写真", 0);
    s.synced("x", Kind::File, Some(d), "a.txt", 11);
    s.entry(Some(d), ".DS_Store", Sort::File, 3);
    s.server.insert("d".into(), There::gone("g", Some("7")));
    s.server.insert("x".into(), There::gone("g", Some("7")));
    let plan = s.plan();
    let [Act::Trash { id, entry: 0, old, all }] = &plan.acts[..] else { panic!("フォルダごと1回で: {plan:?}") };
    assert_eq!((id.as_str(), all.len(), old.len()), ("d", 2, 3));
    assert!(old.iter().any(|(e, b)| *e == 1 && b.hash == Some(hash(11))));

    let mut s = Set::new();
    s.synced("x", Kind::File, None, "a.txt", 11);
    let l = s.there("x");
    (l.blob, l.node.content, l.node.past) = (blob(12), 2, vec![mark(&hash(11))]);
    let plan = s.plan();
    let [Act::Replace { old, row, .. }] = &plan.acts[..] else { panic!("{plan:?}") };
    assert_eq!((old.hash, row.blob.clone()), (Some(hash(11)), blob(12)));
}

/// 行き先を互いにふさいでいるときは、1つをどかす。ただ待つと、止まる
#[test]
fn blocked_places_are_cleared() {
    let to = |plan: &Plan, id: &str| {
        plan.acts.iter().find_map(|a| match a {
            Act::Move { id: i, row, .. } if i == id => Some((row.spot.parent.clone(), row.spot.name.clone())),
            _ => None,
        })
    };
    // 消えたフォルダの中から、フォルダと同じ名前で出てくる
    let mut s = Set::new();
    let d = s.synced("d", Kind::Dir, None, "a", 0);
    s.synced("x", Kind::File, Some(d), "b", 11);
    s.server.insert("d".into(), There::gone("g", Some("7")));
    let l = s.there("x");
    (l.node.name, l.node.parent, l.node.place) = ("a".into(), None, 2);
    let plan = s.plan();
    assert_eq!(to(&plan, "x"), Some((None, "a (2)".into())));
    assert_eq!(plan.acts.len(), 1);

    // これから置くフォルダの中へ、同じ名前のファイルが入る
    let mut s = Set::new();
    s.synced("x", Kind::File, None, "a", 11);
    s.server.insert("d".into(), There::Live(Box::new(live(node(Kind::Dir, "a", None), None))));
    let l = s.there("x");
    (l.node.name, l.node.parent, l.node.place) = ("b".into(), Some("d".into()), 2);
    assert_eq!(to(&s.plan(), "x"), Some((None, "a (2)".into())));
}

/// 同じ名前になった件でも、この端末で動かしたところなら、名前を変えない
#[test]
fn a_moved_item_is_not_renamed() {
    for (moved, want) in [(false, "書く"), (true, "")] {
        let mut s = Set::new();
        let e = s.synced("x", Kind::File, None, "a.txt", 11);
        s.server.insert("w".into(), There::Live(Box::new(live(Node { made: 1, ..node(Kind::File, "a.txt", None) }, blob(12)))));
        if moved {
            s.scan[e].name = Some("b.txt".into());
            // まだ読んでいないので、動かしたことは送れない
            (s.scan[e].stat.mtime, s.scan[e].calm) = (200, false);
        }
        assert_eq!(s.words().replace("置く", "").trim(), want, "{moved}");
    }
}

/// 同じ中身のものがいくつもあれば、どれが動いたのかを、決めつけない
#[test]
fn copies_are_not_taken_for_moves() {
    let mut s = Set::new();
    s.synced("x", Kind::File, None, "a.txt", 11);
    s.synced("y", Kind::File, None, "b.txt", 11);
    s.scan.clear();
    let e = s.entry(None, "c.txt", Sort::File, 11);
    (s.scan[e].stat.ino, s.scan[e].hash) = (99, Some(hash(11)));
    let plan = s.plan();
    assert!(matches!(&plan.acts[..], [Act::Put { id, .. }, Act::Delete { .. }, Act::Delete { .. }] if id == "new1"));
}

/// 印だけを変えたら、番号だけが進む
#[test]
fn changing_only_the_mark() {
    for gone in [false, true] {
        let mut s = Set::new();
        let e = s.synced("x", Kind::File, None, "a.txt", 11);
        s.scan[e].exec = Some(true);
        if gone {
            s.server.insert("x".into(), There::gone("g", Some("7")));
        }
        let plan = s.plan();
        let (to, body, _) = put(&plan);
        assert_eq!((to.content, to.past.len(), to.exec), (2, 0, true));
        assert_eq!(*body == Body::Send(e), gone);
    }
}

/// 答えは、その回の、その件にだけ効く
#[test]
fn answers_are_used_once() {
    let limits = Limits { files: 2, wait: 0, ..Limits::default() };
    let subjects: Vec<Subject> = ["a", "b"]
        .map(|id| Subject { id: id.into(), mark: None, agreed: false, must: false, file: true, bytes: 1, path: id.into() })
        .into();
    for (answer, passes) in [(Answer::Allow, 2), (Answer::Restore, 0)] {
        let mut gate = Gate::default();
        assert!(gate.weigh(Topic::DeletedHere, 0, &limits, &subjects, 100).is_empty());
        assert!(gate.answer(1, answer));
        assert_eq!(gate.weigh(Topic::DeletedHere, 1, &limits, &subjects, 100).len(), passes);
        // 片づいたあとで、また消えた
        assert!(gate.weigh(Topic::DeletedHere, 2, &limits, &[], 100).is_empty());
        assert!(gate.weigh(Topic::DeletedHere, 3, &limits, &subjects, 100).is_empty());
        assert_eq!(gate.questions[&Topic::DeletedHere].no, 2);
    }
    // 消えたものが戻れば、質問も消える
    let mut gate = Gate::default();
    gate.weigh(Topic::DeletedHere, 0, &limits, &subjects, 100);
    gate.weigh(Topic::DeletedHere, 1, &limits, &[], 100);
    assert!(gate.questions.is_empty());
}

#[test]
fn folders() {
    // 消えたフォルダに、足したものがある。フォルダを作り直す
    let mut s = Set::new();
    let d = s.synced("d", Kind::Dir, None, "写真", 0);
    let e = s.entry(Some(d), "新しい.txt", Sort::File, 11);
    s.scan[e].hash = Some(hash(11));
    s.server.insert("d".into(), There::gone("g", Some("7")));
    let plan = s.plan();
    let ids: Vec<_> = plan.acts.iter().map(|a| if let Act::Put { id, .. } = a { id.as_str() } else { "" }).collect();
    assert_eq!(ids, ["new1", "d"]);

    // この端末で消したフォルダに、ほかの端末が足した。フォルダは消さず、置き直す
    let mut s = Set::new();
    s.synced("d", Kind::Dir, None, "写真", 0);
    s.scan.clear();
    s.server.insert("n".into(), There::Live(Box::new(live(node(Kind::File, "n.txt", Some("d")), blob(11)))));
    assert_eq!(s.words(), "忘れる");
    s.rows.clear();
    assert_eq!(s.words(), "置く 置く");

    // 親が消えて、知っている端末がある。同じ ID で作り直す
    s.synced("d", Kind::Dir, None, "写真", 0);
    s.scan.clear();
    s.server.insert("d".into(), There::gone("g", Some("7")));
    let plan = s.plan();
    assert!(matches!(&plan.acts[0], Act::Put { id, node, .. } if id == "d" && node.name == "写真"));
    // だれも知らない
    s.rows.clear();
    let plan = s.plan();
    assert!(matches!(&plan.acts[..], [Act::Put { id, .. }] if id == LOST));
    s.server.insert(LOST.into(), There::Live(Box::new(live(node(Kind::Dir, "戻したもの", None), None))));
    let plan = s.plan();
    assert!(
        matches!(&plan.acts[..], [Act::Make { .. }, Act::Make { id, row }] if id == "n" && row.spot.parent.as_deref() == Some(LOST) && row.node.parent.as_deref() == Some("d"))
    );

    // 中のものを消してから、フォルダを消す
    let mut s = Set::new();
    let d = s.synced("d", Kind::Dir, None, "写真", 0);
    s.synced("a", Kind::File, Some(d), "a.txt", 11);
    s.scan.clear();
    let plan = s.plan();
    assert!(matches!(&plan.acts[..], [Act::Delete { id: a, .. }, Act::Delete { id: d, .. }] if a == "a" && d == "d"));
    // 形の分からない件が中にあるかもしれないあいだは、フォルダを消さない
    s.server.insert("q".into(), There::Strange);
    assert_eq!(s.words(), "消す");
}

fn place(os: Os) -> Place {
    Place { os, root: 10, path: 60 }
}

#[test]
fn shapes_that_are_not_trees() {
    let add = |s: &mut Server, id: &str, name: &str, parent: Option<&str>, made: i64| {
        let node = Node { made, ..node(Kind::Dir, name, parent) };
        s.insert(id.into(), There::Live(Box::new(live(node, None))));
    };
    // 輪は、ID が小さいものを上に出す
    let mut s = Server::new();
    add(&mut s, "b", "b", Some("c"), 1);
    add(&mut s, "c", "c", Some("b"), 1);
    add(&mut s, "d", "d", Some("c"), 1);
    let t = tree::resolve(&s, |_| false, place(Os::Mac));
    assert_eq!([&t.want["b"].parent, &t.want["c"].parent, &t.want["d"].parent].map(|p| p.as_deref()), [None, Some("b"), Some("c")]);

    // 同じ名前は、先に足したものが持つ
    let mut s = Server::new();
    add(&mut s, "a", "写真", None, 9);
    add(&mut s, "b", "写真", None, 3);
    add(&mut s, "c", "写真 (2)", None, 5);
    let t = tree::resolve(&s, |_| false, place(Os::Mac));
    assert_eq!(t.rename, BTreeMap::from([("a".to_string(), "写真 (3)".to_string())]));

    // 長すぎる道、送らない名前。中のものも置かない
    let mut s = Server::new();
    add(&mut s, "a", &"a".repeat(55), None, 1);
    add(&mut s, "b", "b", Some("a"), 1);
    add(&mut s, "c", ".eisdrive", None, 1);
    add(&mut s, "d", "d", Some("c"), 1);
    let t = tree::resolve(&s, |_| false, place(Os::Windows));
    let not = |id: &str| t.want[id].not;
    assert_eq!([not("a"), not("b"), not("c"), not("d")], [Some(Why::Long), Some(Why::Long), Some(Why::Ignored), Some(Why::Ignored)]);
}

/// でたらめな件から、どの端末でも同じ形ができ、名前を直していけば落ち着く
#[test]
fn every_device_sees_the_same_shape() {
    let names = ["a", "A", "が", "か\u{3099}", "b:c", "b：c", "a (2)", "CON", "x"];
    for seed in 0..3000 {
        let mut rng = world::Rng(seed);
        let mut s = Server::new();
        let ids: Vec<String> = (0..8).map(|i| format!("{i}{}", rng.below(100))).collect();
        for id in &ids {
            let parent = if rng.one_in(3) { None } else { Some(rng.pick(&ids).unwrap().clone()) };
            let kind = if rng.one_in(4) { Kind::File } else { Kind::Dir };
            let n = Node { made: rng.below(3) as i64, ..node(kind, rng.pick(&names).unwrap(), parent.as_deref()) };
            let blob = if kind == Kind::File { blob(1) } else { None };
            let there = if rng.one_in(6) { There::gone("g", Some("7")) } else { There::Live(Box::new(live(n, blob))) };
            s.insert(id.clone(), there);
        }
        for round in 0.. {
            assert!(round < 10, "落ち着かない: {seed}");
            let all = [Os::Mac, Os::Windows, Os::Linux].map(|os| tree::resolve(&s, |_| false, Place { os, root: 0, path: 4000 }));
            fn shape<'a>(t: &tree::Tree<'a>) -> BTreeMap<&'a str, (Option<&'a str>, Option<Why>)> {
                t.want.iter().map(|(&id, w)| (id, (w.parent, w.not))).collect()
            }
            assert!(all.iter().all(|t| shape(t) == shape(&all[0]) && t.rename == all[0].rename && t.revive == all[0].revive), "{seed}");
            if all[0].rename.is_empty() && all[0].revive.is_empty() {
                // どの OS でも、同じ場所に同じ名前がない。どれも上までたどれる
                for t in &all {
                    let mut seen = std::collections::HashSet::new();
                    assert!(t.want.values().all(|w| seen.insert((w.parent, key(&w.name)))));
                }
                break;
            }
            // 木はサーバーの姿を借りているので、書き換える前に写す
            let (rename, revive) = (all[0].rename.clone(), all[0].revive.clone());
            for (id, name) in &rename {
                if let Some(There::Live(l)) = s.get_mut(id) {
                    l.node.name = name.clone();
                }
            }
            if revive.contains(LOST) {
                s.insert(LOST.into(), There::Live(Box::new(live(node(Kind::Dir, "戻したもの", None), None))));
            }
        }
    }
}

/// 置けない件を、フォルダにないからといって消さない
#[test]
fn what_cannot_be_placed_is_not_deleted() {
    let mut s = Set::new();
    s.settings.place = place(Os::Windows);
    s.server.insert("x".into(), There::Live(Box::new(live(node(Kind::File, &"a".repeat(70), None), blob(11)))));
    let plan = s.plan();
    assert!(plan.acts.is_empty());
    assert!(plan.notes.contains(&Note::TooLong("x".into())));

    // 使えない名前は、別名で置く。名前を変えなければ、別名は送らない
    let mut s = Set::new();
    s.settings.place = place(Os::Windows);
    s.synced("x", Kind::File, None, "a:b.txt", 11);
    s.rows.get_mut("x").unwrap().spot.name = "a：b.txt".into();
    s.scan[0].name = Some("a：b.txt".into());
    assert_eq!(s.words(), "");
    let d = s.synced("d", Kind::Dir, None, "d", 0);
    s.scan.swap(0, d);
    s.scan[1].up = Some(0);
    let plan = s.plan();
    let to = put(&plan).0;
    assert_eq!((to.name.as_str(), to.parent.as_deref()), ("a:b.txt", Some("d")));

    // 場所にリンクがある
    let mut s = Set::new();
    s.entry(None, "a.txt", Sort::Link, 0);
    s.server.insert("x".into(), There::Live(Box::new(live(node(Kind::File, "a.txt", None), blob(11)))));
    let plan = s.plan();
    assert!(plan.acts.is_empty() && plan.notes.contains(&Note::Blocked("x".into())));
}

#[test]
fn missing_bodies() {
    // フォルダに同じものがあれば、預け直す
    let mut s = Set::new();
    s.synced("x", Kind::File, None, "a.txt", 11);
    s.there("x").missing = true;
    let plan = s.plan();
    let (to, body, _) = put(&plan);
    assert_eq!((to.content, body), (2, &Body::Send(0)));
    // なければ、フォルダの前のものを残し、そう知らせる
    let l = s.there("x");
    (l.blob, l.node.content, l.node.past) = (blob(12), 2, vec![mark(&hash(11))]);
    let plan = s.plan();
    assert!(plan.acts.is_empty() && plan.notes.contains(&Note::NoBody("x".into())));
    s.rows.clear();
    s.scan.clear();
    let plan = s.plan();
    assert!(plan.acts.is_empty() && plan.notes.contains(&Note::NoBody("x".into())));
}

#[test]
fn a_full_group_keeps_files_here() {
    let mut s = Set::new();
    s.settings.most = Some(1);
    s.synced("x", Kind::File, None, "a.txt", 11);
    let e = s.entry(None, "b.txt", Sort::File, 12);
    s.scan[e].hash = Some(hash(12));
    let plan = s.plan();
    assert!(plan.acts.is_empty());
    assert_eq!(plan.notes.iter().collect::<Vec<_>>(), [&Note::Full(1), &Note::Nearly]);
}

/// 「自分だけ」と「家族」の間で動かしたら、移した先が届くまで、元を消さない
#[test]
fn moving_between_groups_waits_for_the_new_copy() {
    let mut from = Set::new();
    from.synced("x", Kind::File, None, "a.txt", 11);
    let mut entry = from.scan.remove(0);
    assert_eq!(from.words(), "消す");
    let scan = vec![entry.clone()];
    from.moving = Moving::of(&Rows::new(), &scan);
    assert_eq!(from.words(), "", "読む前は、番号で分かる");
    (entry.stat.ino, entry.hash) = (99, Some(hash(11)));
    from.moving = Moving::of(&Rows::new(), &vec![entry.clone()]);
    assert_eq!(from.words(), "", "ディスクが違えば、中身で分かる");
    let spot = Spot { parent: None, name: "a.txt".into(), stat: entry.stat, seen: 0 };
    let mut row = Row {
        node: node(Kind::File, "a.txt", None),
        blob: blob(11),
        spot,
        mine: true,
        again: false,
        confirmed: false,
        sent_at: 0,
        fixes: (0, 0),
    };
    from.moving = Moving::of(&Rows::from([("y".into(), row.clone())]), &vec![entry.clone()]);
    assert_eq!(from.words(), "", "送っても、届くまでは待つ");
    row.confirmed = true;
    from.moving = Moving::of(&Rows::from([("y".into(), row)]), &vec![entry]);
    assert_eq!(from.words(), "消す");
}

/// 両方のまとまりで、送った直後に消した同じ中身。届いたと分かれば、待ち合わずに両方消える
#[test]
fn two_unconfirmed_copies_do_not_wait_for_each_other() {
    let gone = || {
        let mut s = Set::new();
        s.synced("x", Kind::File, None, "a.txt", 11);
        s.rows.get_mut("x").unwrap().confirmed = false;
        s.scan.clear();
        s
    };
    let mut both = [gone(), gone()];
    for want in ["知る", "消す"] {
        let moving = [0, 1].map(|i| Moving::of(&both[1 - i].rows, &both[1 - i].scan));
        for (s, moving) in both.iter_mut().zip(moving) {
            s.moving = moving;
            let plan = s.plan();
            assert_eq!(plan.acts.iter().map(word).collect::<Vec<_>>(), [want]);
            if let Act::Know { id, row } = &plan.acts[0] {
                s.rows.insert(id.clone(), (**row).clone());
            }
        }
    }

    // まだ届いていない
    let mut s = gone();
    s.moving.contents.insert(hash(11));
    s.there("x").pending = true;
    assert_eq!(s.words(), "");
    // 送ったものが断られ、サーバーは古い中身のまま
    let mut s = gone();
    s.moving.contents.insert(hash(12));
    let row = s.rows.get_mut("x").unwrap();
    (row.blob, row.node.content, row.node.past) = (blob(12), 2, vec![mark(&hash(11))]);
    assert_eq!(s.words(), "");
    // 名前だけが違うのは、中身が届いている
    let mut s = gone();
    s.moving.contents.insert(hash(11));
    let row = s.rows.get_mut("x").unwrap();
    (row.node.name, row.node.place) = ("b.txt".into(), 2);
    assert_eq!(s.words(), "知る");
}

/// 届いたことを控えに書く回も、多く消えた質問は、同じ数で出る
#[test]
fn unconfirmed_deletions_are_counted_the_same() {
    for (gone, asks) in [(9, false), (10, true)] {
        let mut s = many(40);
        s.rows.values_mut().for_each(|r| r.confirmed = false);
        s.scan.truncate(40 - gone);
        let plan = s.plan();
        let count = |want: &str| plan.acts.iter().filter(|a| word(a) == want).count();
        // 残っている件も「知る」になる
        assert_eq!((count("消す"), count("知る")), if asks { (0, 40) } else { (gone, 40 - gone) });
        assert_eq!(s.gate.questions.get(&Topic::DeletedHere).map(|q| q.ids.len()), asks.then_some(gone));
    }
}

fn many(count: u64) -> Set {
    let mut s = Set::new();
    for i in 0..count {
        s.synced(&format!("f{i:03}"), Kind::File, None, &format!("{i}.txt"), 1000 + i);
    }
    s
}

#[test]
fn asking_before_many_deletions() {
    // 40 のうち 9 つまでは、聞かない。10 で、全体の4分の1になる
    for (gone, asks) in [(9, false), (10, true)] {
        let mut s = many(40);
        s.scan.truncate(40 - gone);
        assert_eq!(s.plan().acts.len(), if asks { 0 } else { gone }, "{gone}");
        assert_eq!(s.gate.questions.len(), usize::from(asks));
    }
    // 大きさでも聞く
    let mut s = many(40);
    s.settings.limits.bytes = 1000;
    s.scan.truncate(39);
    assert!(s.plan().acts.is_empty());

    let mut s = many(40);
    let new = s.entry(None, "新しい.txt", Sort::File, 5);
    s.scan[new].hash = Some(hash(5));
    s.scan.drain(20..40);
    let plan = s.plan();
    assert_eq!(plan.acts.len(), 1, "足すことは、止めない");
    let q = s.gate.questions[&Topic::DeletedHere].clone();
    assert_eq!((q.files, q.ids.len(), q.examples.len()), (20, 20, 10));
    // 何日待っても、答えがなければ消さない
    let plan = s.plan_at(NOW + 30 * 86_400_000);
    assert!(plan.acts.iter().all(|a| !matches!(a, Act::Delete { .. })));
    assert_eq!(s.gate.questions[&Topic::DeletedHere].no, q.no);
    // 答えは、質問に入っていた件にだけ効く
    s.scan.truncate(5);
    assert!(s.gate.answer(q.no, Answer::Allow));
    assert!(!s.gate.answer(q.no, Answer::Allow));
    let plan = s.plan();
    assert_eq!(plan.acts.iter().filter(|a| matches!(a, Act::Delete { .. })).count(), 20);
    assert_eq!(s.gate.questions[&Topic::DeletedHere].files, 15);
    // 戻す
    let no = s.gate.questions[&Topic::DeletedHere].no;
    s.gate.answer(no, Answer::Restore);
    let plan = s.plan();
    assert_eq!(plan.acts.iter().filter(|a| matches!(a, Act::Forget { .. })).count(), 15);
}

/// 少しずつ消えても、1時間の合計で数える
#[test]
fn slow_deletions_add_up() {
    let mut s = many(100);
    for n in 1..=30 {
        s.scan.pop();
        let plan = s.plan_at(NOW + n * 60_000);
        let gone: Vec<_> = plan.acts.iter().filter_map(|a| if let Act::Delete { id, .. } = a { Some(id.clone()) } else { None }).collect();
        for id in gone {
            s.rows.remove(&id);
            s.server.insert(id, There::gone("g", Some("7")));
        }
    }
    assert_eq!(s.rows.len(), 100 - 24, "4分の1になったところで、止まる");
    assert_eq!(s.gate.questions.len(), 1);
    // 1時間を過ぎた分は、数えない
    let mut s = many(100);
    for n in 1..=30 {
        s.scan.pop();
        for a in s.plan_at(NOW + n * 600_000).acts {
            if let Act::Delete { id, .. } = a {
                s.rows.remove(&id);
                s.server.insert(id, There::gone("g", Some("7")));
            }
        }
    }
    assert!(s.gate.questions.is_empty());
}

#[test]
fn asking_about_the_other_directions() {
    // サーバーから来た大量の削除
    let mut s = many(40);
    for i in 0..20 {
        s.server.insert(format!("f{i:03}"), There::gone("g", Some("7")));
    }
    assert!(s.plan().acts.is_empty());
    let q = s.gate.questions[&Topic::DeletedThere].no;
    s.gate.answer(q, Answer::Restore);
    assert_eq!(s.plan().acts.iter().filter(|a| matches!(a, Act::Put { .. })).count(), 20);

    // 中身が一度に変わった
    for (count, asks) in [(49, false), (50, true)] {
        let mut s = many(90);
        for i in 0..count {
            s.edit(i, 5000 + i as u64);
        }
        assert_eq!(s.plan().acts.is_empty(), asks);
        if asks {
            let q = s.gate.questions[&Topic::ChangedHere].no;
            s.gate.answer(q, Answer::Restore);
            // 変わったほうはゴミ箱へ移り、次に、サーバーのものを置く
            let plan = s.plan();
            assert_eq!(plan.acts.iter().filter(|a| matches!(a, Act::Trash { .. })).count(), 50);
        }
    }
}

/// 消えたのに気づいてすぐは、送らない
#[test]
fn a_deletion_waits_a_little() {
    let mut s = many(1);
    s.settings.limits.wait = 30_000;
    let entry = s.scan.pop().unwrap();
    assert!(s.plan_at(NOW).acts.is_empty());
    assert!(s.plan_at(NOW + 29_000).acts.is_empty());
    // 戻ってきたら、数え直す
    s.scan.push(entry);
    assert!(s.plan_at(NOW + 29_500).acts.is_empty());
    s.scan.pop();
    assert!(s.plan_at(NOW + 31_000).acts.is_empty());
    assert_eq!(s.plan_at(NOW + 61_000).acts.len(), 1);
}

#[test]
fn is_this_the_usual_folder() {
    let root = Root { there: true, device: 1, ino: 2, mark: Some((9, 5)), empty: false };
    let known = Known { device: 1, ino: 2, mark: (9, 5), rows: true };
    for (root, want) in [
        (root, Health::Good),
        (Root { there: false, mark: None, ..root }, Health::Missing),
        (Root { there: false, ..root }, Health::Missing),
        (Root { mark: None, ..root }, Health::Replaced),
        (Root { mark: Some((8, 5)), ..root }, Health::Replaced),
        (Root { device: 3, ..root }, Health::Replaced),
        (Root { ino: 3, ..root }, Health::Replaced),
        (Root { empty: true, ..root }, Health::Empty),
        (Root { mark: Some((9, 6)), ..root }, Health::Good),
        (Root { mark: Some((9, 4)), ..root }, Health::Rewound),
        (Root { mark: Some((9, 7)), ..root }, Health::Rewound),
    ] {
        assert_eq!(health(root, known), want, "{root:?}");
    }
    assert_eq!(health(Root { empty: true, ..root }, Known { rows: false, ..known }), Health::Good);
}

#[test]
fn the_form_of_an_item() {
    let mut n = node(Kind::File, "a\"b\n.txt", Some("p"));
    (n.content, n.past, n.mtime, n.exec) = (3, vec!["01020304".into()], -5, true);
    assert_eq!(node::read(&node::write(&n)), Some(n.clone()));
    let d = node(Kind::Dir, "写真", None);
    assert_eq!(node::write(&d), r#"{"v":1,"k":"d","n":"写真","p":1,"made":5}"#);
    assert_eq!(node::read(&node::write(&d)), Some(d));
    let good = node::write(&n);
    for (from, to) in [
        ("\"v\":1", "\"v\":2"),
        ("\"v\":1,", ""),
        ("\"k\":\"f\"", "\"k\":\"g\""),
        ("\"in\":\"p\"", "\"in\":\"../p\""),
        ("\"in\":\"p\"", "\"in\":null"),
        ("\"p\":1", "\"p\":1.5"),
        ("\"c\":3", "\"c\":\"3\""),
        ("\"o\":[", "\"o\":[1,"),
    ] {
        let bad = good.replace(from, to);
        assert_ne!(bad, good);
        assert_eq!(node::read(&bad), None, "{bad}");
    }
    assert_eq!(node::read("[]"), None);
    // 種類と中身が合わない
    assert_eq!(There::live(&good, None, false, "1".into(), false), There::Strange);
}

/// 速さとメモリを測る。`cargo test -p eisdrive --release --test table -- --ignored --nocapture`
#[test]
#[ignore]
fn ten_thousand_files() {
    let mut s = Set::new();
    for d in 0..1000 {
        let e = s.synced(&format!("d{d:015}"), Kind::Dir, None, &format!("フォルダ {d}"), 0);
        // synced は番号から親を探すので、数が多いと遅い。中のものは、直接作る
        for f in 0..10 {
            let (id, name) = (format!("f{d:04}{f:011}"), format!("写真 {f}.jpg"));
            let token = d * 10 + f + 100;
            let file = node(Kind::File, &name, Some(&format!("d{d:015}")));
            let i = s.entry(Some(e), &name, Sort::File, token);
            let spot = Spot { parent: file.parent.clone(), name, stat: s.scan[i].stat, seen: NOW - 50_000 };
            s.server.insert(id.clone(), There::Live(Box::new(live(file.clone(), blob(token)))));
            s.rows.insert(
                id,
                Row { node: file, blob: blob(token), spot, mine: false, again: false, confirmed: true, sent_at: 0, fixes: (0, 0) },
            );
        }
    }
    let kb = |key: &str| {
        let all = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        all.lines().find(|l| l.starts_with(key)).map(str::to_string).unwrap_or_default()
    };
    println!("前 {}", kb("VmRSS"));
    for _ in 0..3 {
        let at = std::time::Instant::now();
        assert!(s.plan().acts.is_empty());
        println!("変更なし {:?}", at.elapsed());
    }
    println!("後 {}", kb("VmHWM"));
    s.scan[0].name = Some("新しい名前".into());
    let at = std::time::Instant::now();
    assert_eq!(s.plan().acts.len(), 1);
    println!("フォルダの名前を1つ変えた {:?}", at.elapsed());
}

/// 答えの件を、1つ足す
fn agreed(s: &mut Set, id: &str, at: i64, marks: &[String]) {
    let data =
        format!("{{\"v\":1,\"k\":\"a\",\"at\":{at},\"ok\":[{}]}}", marks.iter().map(|m| format!("\"{m}\"")).collect::<Vec<_>>().join(","));
    s.server.insert(id.into(), There::live(&data, None, false, "9".into(), false));
}
fn trashed(plan: &Plan) -> usize {
    plan.acts.iter().filter(|a| matches!(a, Act::Trash { .. })).count()
}
/// 40 のうち 20 が、ほかの端末で消えた。i 番目の削除の番号は `d{i}`、消した版は 7
fn gone_there() -> (Set, Vec<String>) {
    let mut s = many(40);
    for i in 0..20 {
        s.server.insert(format!("f{i:03}"), There::gone(&format!("d{i}"), Some("7")));
    }
    (s, (0..20).map(|i| format!("d{i}.7")).collect())
}

/// 答えは、その件の、その版が、そのとき消された分にだけ効く
#[test]
fn an_answer_fits_exactly_what_was_shown() {
    let (mut s, marks) = gone_there();
    agreed(&mut s, "ok", NOW, &marks);
    assert_eq!((trashed(&s.plan()), s.gate.last), (20, 0));

    type Break = fn(&mut Set, &mut Vec<String>);
    let ways: [(&str, Break); 6] = [
        ("消し直した", |s, _| {
            (0..20).for_each(|i| drop(s.server.insert(format!("f{i:03}"), There::gone(&format!("e{i}"), Some("7")))))
        }),
        ("違う版を消した", |s, _| {
            (0..20).for_each(|i| drop(s.server.insert(format!("f{i:03}"), There::gone(&format!("d{i}"), Some("8")))))
        }),
        ("消した版が分からない", |s, _| {
            (0..20).for_each(|i| drop(s.server.insert(format!("f{i:03}"), There::gone(&format!("d{i}"), None))))
        }),
        ("印の形が違う", |_, m| m[3] = "d3".into()),
        ("印が多すぎる", |_, m| m.extend((0..eisdrive::consent::MOST).map(|i| format!("x{i}.7")))),
        ("空", |_, m| m.clear()),
    ];
    for (what, change) in ways {
        let (mut s, mut marks) = gone_there();
        change(&mut s, &mut marks);
        agreed(&mut s, "ok", NOW, &marks);
        assert_eq!((trashed(&s.plan()), s.gate.questions[&Topic::DeletedThere].files), (0, 20), "{what}");
    }
    // 知らない版の答え、読めない答え。答えの件だとは分かるので、フォルダを消すのは止めない
    for data in [
        r#"{"v":2,"k":"a","at":1,"ok":["d0.7"]}"#,
        r#"{"v":1,"k":"a","at":"x","ok":["d0.7"]}"#,
        r#"{"v":1,"k":"a","at":1,"ok":["d0.7",3]}"#,
        r#"{"k":"a"}"#,
    ] {
        let there = There::live(data, None, false, "9".into(), false);
        assert!(matches!(&there, There::Consent(c, _) if c.marks.is_empty() && c.at.is_none()), "{data}");
        let mut s = Set::new();
        s.synced("d", Kind::Dir, None, "写真", 0);
        s.scan.clear();
        s.server.insert("ok".into(), there);
        assert_eq!(s.words(), "消す", "{data}");
    }
}

/// この端末でなくなったものを、ほかの端末へ広げる前の質問には、届いている答えを使わない
#[test]
fn an_answer_does_not_cover_what_vanished_here() {
    let mut s = many(40);
    agreed(&mut s, "ok", NOW, &(0..20).map(|_| "7.7".to_string()).chain((0..20).map(|i| format!("d{i}.7"))).collect::<Vec<_>>());
    s.scan.truncate(20);
    assert!(s.plan().acts.is_empty());
    assert_eq!(s.gate.questions[&Topic::DeletedHere].files, 20);
}

/// 答えの済んだ分は、聞くかどうかの数に入れない
#[test]
fn answered_deletions_are_not_counted() {
    for (more, asks) in [(9, false), (10, true)] {
        let mut s = many(80);
        for i in 0..40 + more {
            s.server.insert(format!("f{i:03}"), There::gone(&format!("d{i}"), Some("7")));
        }
        agreed(&mut s, "ok", NOW, &(0..40).map(|i| format!("d{i}.7")).collect::<Vec<_>>());
        assert_eq!(trashed(&s.plan()), if asks { 40 } else { 49 });
        assert_eq!(s.gate.questions.get(&Topic::DeletedThere).map(|q| q.files), asks.then_some(10));
        assert_eq!(s.gate.passed.len(), if asks { 0 } else { 9 }, "答えの済んだ分は、1時間の合計にも残さない");
    }
}

/// 消えたことが先に届いても、少し待つ間に答えが届けば、聞かない。待つ間も、消さない
#[test]
fn an_answer_that_comes_a_little_later() {
    let hold = Limits::default().hold;
    for (at, asks) in [(hold - 1, false), (hold, true)] {
        let (mut s, marks) = gone_there();
        s.settings.limits.hold = hold;
        assert!(s.plan().acts.is_empty() && s.gate.questions.is_empty());
        // 待つ間に増えた分も、出すときの質問に入る
        s.server.insert("f020".into(), There::gone("d20", Some("7")));
        assert!(s.plan_at(NOW + at).acts.is_empty());
        assert_eq!(s.gate.questions.get(&Topic::DeletedThere).map(|q| q.files), asks.then_some(21));
        agreed(&mut s, "ok", NOW, &marks);
        assert_eq!((trashed(&s.plan_at(NOW + at)), s.gate.questions.len()), (21, 0), "残りの1つは、聞く数より少ない");
    }
}

/// 答えの件は、フォルダの件の数にも、消えた件の数にも入らない。90日たったら片づける
#[test]
fn an_answer_is_not_a_thing_in_the_folder() {
    let mut s = many(3);
    s.settings.most = Some(4);
    let e = s.entry(None, "新しい.txt", Sort::File, 5);
    s.scan[e].hash = Some(hash(5));
    for i in 0..30 {
        agreed(&mut s, &format!("ok{i}"), NOW, &["d.7".into()]);
    }
    assert_eq!(s.words(), "書く", "上限の数に入れない");
    s.scan.pop();
    s.settings.most = None;
    let days = |n: i64| NOW + n * 86_400_000;
    assert!(s.plan_at(days(90)).acts.is_empty());
    let plan = s.plan_at(days(90) + 1);
    let ids: std::collections::HashSet<&Id> =
        plan.acts.iter().map(|a| if let Act::Delete { id, .. } = a { id } else { panic!("{a:?}") }).collect();
    assert_eq!((ids.len(), s.gate.last), (30, 0));
    for i in 0..30 {
        s.server.insert(format!("ok{i}"), There::gone(&format!("z{i}"), Some("9")));
    }
    let plan = s.plan_at(days(91));
    assert!(plan.acts.is_empty() && plan.notes.is_empty() && s.gate.questions.is_empty());
    // 片づいたあとも、フォルダを消せる
    s.synced("d", Kind::Dir, None, "写真", 0);
    s.scan.pop();
    assert_eq!(s.words(), "消す");
}

/// 前の中身の印が、8個どうし埋まっている。同じ印があれば、互いに知らずに直したもの。なければ `c` で決めるが、
/// この端末で直した中身を替えるときは、届いたあとでも、別の名前で残す
#[test]
fn both_sides_have_eight_marks() {
    let marks = |from: u64| (0..PAST as u64).map(|n| mark(&hash(from + n))).collect::<Vec<_>>();
    for (shared, content, mine, confirmed, want) in [
        (true, 20, true, true, "両方"),
        (true, 5, true, true, "両方"),
        (true, 20, false, true, "替える"),
        (false, 20, true, true, "両方"),
        (false, 10, true, true, "両方"),
        (false, 20, true, false, "両方"),
        (false, 5, true, false, "両方"),
        (false, 20, false, true, "替える"),
        // 古いことしか分からない中身に、戻された。負けたほうを直した端末が、残す
        (false, 5, true, true, "書く"),
        (false, 5, false, true, "書く"),
    ] {
        let mut s = Set::new();
        s.synced("x", Kind::File, None, "a.txt", 11);
        let row = s.rows.get_mut("x").unwrap();
        (row.node.content, row.node.past, row.mine, row.confirmed) = (10, marks(100), mine, confirmed);
        let l = s.there("x");
        (l.blob, l.node.content, l.node.past) = (blob(12), content, marks(if shared { 107 } else { 200 }));
        assert_eq!(s.words(), want, "{shared} {content} {mine} {confirmed}");
    }
}

/// 「戻したもの」の件が読めない形なら、同じ書き込みを出し続けない
#[test]
fn an_unreadable_lost_folder() {
    let lost = |data: &str, blob| There::live(data, blob, false, "3".into(), false);
    for there in [
        lost(r#"{"v":2,"k":"d"}"#, None),
        lost(r#"{"v":1,"k":"a","at":1,"ok":[]}"#, None),
        There::Live(Box::new(live(node(Kind::File, "戻したもの", None), blob(3)))),
    ] {
        let mut s = Set::new();
        s.server.insert("x".into(), There::Live(Box::new(live(node(Kind::File, "a", Some("どこにもない")), blob(1)))));
        let readable = matches!(there, There::Live(_));
        s.server.insert(LOST.into(), there);
        let plan = s.plan();
        assert!(plan.acts.iter().all(|a| !matches!(a, Act::Put { .. })), "{plan:?}");
        assert!(readable || plan.notes.contains(&Note::Unreadable(LOST.into())));
    }
}

/// 番号が上限に来ている件は、書くと、どの端末でも読めなくなるので、書かない
#[test]
fn numbers_at_the_end() {
    const LAST: i64 = (1 << 53) - 1;
    for (content, place, want) in [(LAST - 1, 1, "書く"), (LAST, 1, ""), (1, LAST, "")] {
        let mut s = Set::new();
        let e = s.synced("x", Kind::File, None, "a", 11);
        for n in [
            &mut s.rows.get_mut("x").unwrap().node,
            &mut s.server.get_mut("x").map(|t| if let There::Live(l) = t { l } else { panic!() }).unwrap().node,
        ] {
            (n.content, n.place) = (content, place);
        }
        if place == 1 {
            s.edit(e, 12);
        } else {
            s.scan[e].name = Some("b".into());
        }
        let plan = s.plan();
        assert_eq!(plan.acts.iter().map(word).collect::<Vec<_>>().join(" "), want);
        assert_eq!(plan.notes.contains(&Note::Spent("x".into())), want.is_empty());
    }
}

/// 量が多くても、2乗で遅くならない。時間は機械によるので、ふだんは回さない
#[test]
#[ignore]
fn many_at_once() {
    for n in [4000, 8000] {
        // 控えをなくし、フォルダの中身が全部違う
        let mut s = Set::new();
        for i in 0..n {
            s.synced(&format!("f{i:05}"), Kind::File, None, &format!("{i}.txt"), 10_000 + i);
            s.scan[i as usize].hash = Some(hash(50_000 + i));
        }
        s.rows.clear();
        let start = std::time::Instant::now();
        assert_eq!(s.plan().acts.len(), n as usize);
        let first = start.elapsed();
        // 同じ名前の件が並ぶ
        let mut s = Set::new();
        for i in 0..n {
            s.server.insert(format!("f{i:05}"), There::Live(Box::new(live(node(Kind::File, "a.txt", None), blob(i)))));
        }
        let start = std::time::Instant::now();
        s.plan();
        println!("{n} 件：全部違う {first:?}、同じ名前 {:?}", start.elapsed());
    }
}

/// 答えてから次に決めるまでの間に、消し直された。前の答えは、「戻す」でも効かない
#[test]
fn deleted_again_just_after_the_answer() {
    for again in [false, true] {
        let (mut s, _) = gone_there();
        assert!(s.plan().acts.is_empty());
        let no = s.gate.questions[&Topic::DeletedThere].no;
        assert!(s.gate.answer(no, Answer::Restore));
        if again {
            (0..20).for_each(|i| drop(s.server.insert(format!("f{i:03}"), There::gone(&format!("e{i}"), Some("7")))));
        }
        let puts = s.plan().acts.iter().filter(|a| matches!(a, Act::Put { .. })).count();
        assert_eq!((puts, s.gate.questions.len()), if again { (0, 1) } else { (20, 0) }, "{again}");
    }
}

/// 別のことを聞いている間に、中のフォルダが空のフォルダに替わった。その質問が済んだあとでも、忘れずに聞く
#[test]
fn a_swapped_folder_is_remembered_while_asking() {
    let mut s = many(40);
    let dir = s.synced("d", Kind::Dir, None, "外付け", 0);
    let inside = s.synced("in", Kind::File, Some(dir), "中.txt", 500);
    // 先に、ほかの20個が消えて、聞いている
    let gone: BTreeSet<String> = (0..20).map(|i| format!("f{i:03}")).collect();
    for e in s.scan.iter_mut().take(20) {
        // 送らない名前の、別のもの
        e.name = Some(".DS_Store".into());
        e.stat.ino += 10_000;
    }
    assert!(s.plan().acts.is_empty());
    assert_eq!(s.gate.questions[&Topic::DeletedHere].files, 20);
    s.scan[dir].stat.ino = 9_999;
    s.scan.remove(inside);
    for act in s.plan().acts {
        let Act::Know { id, row } = act else { panic!("{act:?}") };
        s.rows.insert(id, *row);
    }
    let no = s.gate.questions[&Topic::DeletedHere].no;
    assert!(s.gate.answer(no, Answer::Allow));
    let deleted: BTreeSet<String> =
        s.plan().acts.into_iter().filter_map(|a| if let Act::Delete { id, .. } = a { Some(id) } else { None }).collect();
    assert_eq!(deleted, gone);
    assert_eq!(s.gate.questions[&Topic::DeletedHere].ids.keys().collect::<Vec<_>>(), ["in"]);
}

/// 中身が4つ変わって、聞かれた姿
fn changed_here() -> (Set, u64) {
    let mut s = Set::new();
    s.settings.limits.changed = 2;
    for (i, id) in ["a", "b", "c", "d"].into_iter().enumerate() {
        let e = s.synced(id, Kind::File, None, id, 11 + i as u64);
        s.edit(e, 21 + i as u64);
    }
    assert!(s.plan().acts.is_empty());
    let no = s.gate.questions[&Topic::ChangedHere].no;
    (s, no)
}
fn sent_or_trashed(plan: &Plan) -> Vec<&str> {
    let ids = plan.acts.iter().filter_map(|a| match a {
        Act::Put { id, .. } | Act::Trash { id, .. } => Some(id.as_str()),
        _ => None,
    });
    let mut ids: Vec<_> = ids.collect();
    ids.sort();
    ids
}

/// 中身の質問の答えは、答えたときの中身にだけ効く
#[test]
fn an_answer_about_changes_does_not_cover_later_edits() {
    for answer in [Answer::Restore, Answer::Allow] {
        let (mut s, no) = changed_here();
        assert!(s.gate.answer(no, answer));
        // 中身が同じなら、何回見ても効く
        for _ in 0..2 {
            assert_eq!(sent_or_trashed(&s.plan()), ["a", "b", "c", "d"], "{answer:?}");
        }
        s.edit(0, 31);
        s.edit(1, 32);
        assert_eq!(sent_or_trashed(&s.plan()), ["c", "d"], "{answer:?}");
        let q = &s.gate.questions[&Topic::ChangedHere];
        assert_eq!(q.ids.keys().collect::<Vec<_>>(), ["a", "b"], "{answer:?}");
    }
}

/// 「戻す」のあと、開いていて移せない間も、中身が同じなら、答えは残る
#[test]
fn an_answer_to_restore_waits_for_an_open_file() {
    let (mut s, no) = changed_here();
    assert!(s.gate.answer(no, Answer::Restore));
    s.scan.iter_mut().for_each(|e| e.locked = true);
    for _ in 0..2 {
        assert_eq!(s.words(), "");
        assert!(s.gate.questions.is_empty());
    }
    s.scan.iter_mut().for_each(|e| e.locked = false);
    assert_eq!(sent_or_trashed(&s.plan()), ["a", "b", "c", "d"]);
}

/// 開き直した直後のように、まだ読んでいない件がある回をはさんでも、「戻す」は効く
#[test]
fn an_answer_to_restore_changes_outlives_a_round_before_reading() {
    let (mut s, no) = changed_here();
    assert!(s.gate.answer(no, Answer::Restore));
    s.scan[0].hash = None;
    assert_eq!(s.words(), "読む ごみ箱 ごみ箱 ごみ箱");
    s.edit(0, 21);
    assert_eq!(s.words(), "ごみ箱 ごみ箱 ごみ箱 ごみ箱");
}

#[test]
fn an_answer_to_restore_deletions_from_others_outlives_a_round_before_reading() {
    let mut s = many(40);
    for i in 0..20 {
        s.server.insert(format!("f{i:03}"), There::gone("g", Some("7")));
    }
    assert!(s.plan().acts.is_empty());
    let no = s.gate.questions[&Topic::DeletedThere].no;
    assert!(s.gate.answer(no, Answer::Restore));
    s.scan[0].stat.ctime = 200;
    s.plan();
    // 置き直した19件は、サーバーに届いた
    for i in 1..20 {
        let row = &s.rows[&format!("f{i:03}")];
        let there = There::Live(Box::new(live(row.node.clone(), row.blob.clone())));
        s.server.insert(format!("f{i:03}"), there);
    }
    s.scan[0].hash = Some(hash(1000));
    let plan = s.plan();
    assert_eq!(plan.acts.iter().filter(|a| matches!(a, Act::Put { .. })).count(), 1);
    assert!(!plan.acts.iter().any(|a| matches!(a, Act::Trash { .. })), "{:?}", plan.acts);
}

/// 中の見えないフォルダがある回をはさむ
#[test]
fn an_answer_to_restore_deletions_here_outlives_a_round_without_seeing() {
    let mut s = Set::new();
    s.synced("d", Kind::Dir, None, "d", 1);
    s.synced("in", Kind::File, Some(0), "in", 2);
    for i in 0..20 {
        s.synced(&format!("f{i:03}"), Kind::File, None, &format!("{i}.txt"), 1000 + i);
    }
    s.scan.truncate(1);
    assert!(s.plan().acts.is_empty());
    let no = s.gate.questions[&Topic::DeletedHere].no;
    assert!(s.gate.answer(no, Answer::Restore));
    s.scan[0].unread = true;
    s.plan();
    s.scan[0].unread = false;
    let plan = s.plan();
    assert!(plan.acts.iter().any(|a| matches!(a, Act::Forget { id } if id == "in")), "{:?}", plan.acts);
    assert!(!plan.acts.iter().any(|a| matches!(a, Act::Delete { .. })), "{:?}", plan.acts);
}

/// 読んだら、答えたときと違う中身だった。「戻す」は効かない
#[test]
fn an_answer_to_restore_does_not_cover_what_is_read_later() {
    let (mut s, no) = changed_here();
    assert!(s.gate.answer(no, Answer::Restore));
    s.scan[0].hash = None;
    s.plan();
    s.edit(0, 31);
    assert_eq!(s.words(), "書く ごみ箱 ごみ箱 ごみ箱");
}

/// サーバーの姿が分からない回。送れなかった分は `Strange`、まだ分からない件は一覧にない
fn hide(s: &mut Set, id: &str, strange: bool) -> There {
    let was = if strange { s.server.insert(id.into(), There::Strange) } else { s.server.remove(id) };
    was.expect("ある件")
}
fn ids<'a>(plan: &'a Plan, what: &str) -> Vec<&'a str> {
    let acts = plan.acts.iter().filter(|a| word(a) == what);
    acts.filter_map(|a| match a {
        Act::Put { id, .. } | Act::Delete { id, .. } | Act::Trash { id, .. } | Act::Forget { id } => Some(id.as_str()),
        _ => None,
    })
    .collect()
}

/// 1件だけが分からなくなる。答えをなくすと、聞く数より少ないので、聞かずに進む
#[test]
fn an_answer_to_restore_deletions_from_others_outlives_a_round_without_the_server() {
    for (strange, again) in [(true, false), (false, false), (true, true), (false, true)] {
        let (mut s, _) = gone_there();
        assert!(s.plan().acts.is_empty());
        let no = s.gate.questions[&Topic::DeletedThere].no;
        assert!(s.gate.answer(no, Answer::Restore));
        let was = hide(&mut s, "f000", strange);
        s.plan();
        // `again` は、分からない間に消し直された
        s.server.insert("f000".into(), if again { There::gone("e", Some("7")) } else { was });
        let plan = s.plan();
        let want: &[&str] = if again { &["f000"] } else { &[] };
        assert_eq!(ids(&plan, "ごみ箱"), want, "{strange} {again}");
        assert_eq!(ids(&plan, "書く").len(), 20 - want.len(), "{strange} {again}");
    }
}

#[test]
fn an_answer_to_restore_deletions_here_outlives_a_round_without_the_server() {
    for (strange, again) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut s = many(40);
        s.scan.truncate(20);
        assert!(s.plan().acts.is_empty());
        let no = s.gate.questions[&Topic::DeletedHere].no;
        assert!(s.gate.answer(no, Answer::Restore));
        let was = hide(&mut s, "f039", strange);
        s.plan();
        s.server.insert("f039".into(), was);
        // `again` は、分からない間に版が替わった
        if again {
            s.there("f039").ver = "8".into();
        }
        let plan = s.plan();
        let want: &[&str] = if again { &["f039"] } else { &[] };
        assert_eq!(ids(&plan, "消す"), want, "{strange} {again}");
        assert_eq!(ids(&plan, "忘れる").len(), 20 - want.len(), "{strange} {again}");
    }
}

#[test]
fn an_answer_to_restore_changes_outlives_a_round_without_the_server() {
    for (strange, again) in [(true, false), (false, false), (true, true), (false, true)] {
        let (mut s, no) = changed_here();
        assert!(s.gate.answer(no, Answer::Restore));
        let was = hide(&mut s, "a", strange);
        s.plan();
        s.server.insert("a".into(), was);
        // `again` は、分からない間に直した
        if again {
            s.edit(0, 31);
        }
        let plan = s.plan();
        let want: &[&str] = if again { &["a"] } else { &[] };
        assert_eq!(ids(&plan, "書く"), want, "{strange} {again}");
        assert_eq!(ids(&plan, "ごみ箱").len(), 4 - want.len(), "{strange} {again}");
    }
}

/// 消した印の番号がないと、分からない間の別の削除を見分けられない。「消してよい」は残さず、もう一度聞く
#[test]
fn an_agreement_without_a_deletion_number_does_not_outlive_a_round_without_the_server() {
    for (answer, strange) in [(Answer::Allow, true), (Answer::Allow, false), (Answer::Restore, true), (Answer::Restore, false)] {
        let mut s = many(40);
        for i in 0..20 {
            s.server.insert(format!("f{i:03}"), There::Gone(None));
        }
        assert!(s.plan().acts.is_empty());
        let no = s.gate.questions[&Topic::DeletedThere].no;
        assert!(s.gate.answer(no, answer));
        let was: Vec<There> = (0..20).map(|i| hide(&mut s, &format!("f{i:03}"), strange)).collect();
        s.plan();
        for (i, there) in was.into_iter().enumerate() {
            s.server.insert(format!("f{i:03}"), there);
        }
        let plan = s.plan();
        let allow = answer == Answer::Allow;
        assert_eq!((ids(&plan, "ごみ箱").len(), s.gate.questions.len()), (0, usize::from(allow)), "{answer:?} {strange}");
        assert_eq!(ids(&plan, "書く").len(), if allow { 0 } else { 20 }, "{answer:?} {strange}");
    }
}

/// 開いているファイルは、名前も場所も印も変えない。鍵がなくなったら、する
#[test]
fn an_open_file_is_not_renamed() {
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a.txt", 11);
    let l = s.there("x");
    (l.node.name, l.node.place) = ("b.txt".into(), 2);
    s.scan[e].locked = true;
    assert_eq!(s.words(), "");
    // 行き先をふさいでいる間は、ほかの件は待つ
    s.synced("y", Kind::File, None, "c.txt", 12);
    let l = s.there("y");
    (l.node.name, l.node.place) = ("a.txt".into(), 2);
    assert_eq!(s.words(), "");
    s.scan[e].locked = false;
    assert_eq!(s.words(), "動かす 動かす");
}

#[test]
fn the_mark_of_an_open_file_is_not_changed() {
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a.sh", 11);
    let l = s.there("x");
    (l.node.exec, l.node.content) = (true, 2);
    s.scan[e].locked = true;
    assert_eq!(s.words(), "");
    s.scan[e].locked = false;
    assert_eq!(s.words(), "印");
}

/// 中の中で開いているだけでも、フォルダは動かさない
#[test]
fn a_folder_with_an_open_file_is_not_moved() {
    let mut s = Set::new();
    let d = s.synced("d", Kind::Dir, None, "写真", 0);
    let inner = s.synced("i", Kind::Dir, Some(d), "中", 0);
    let e = s.synced("x", Kind::File, Some(inner), "a.txt", 11);
    let l = s.there("d");
    (l.node.name, l.node.place) = ("旅行".into(), 2);
    s.scan[e].locked = true;
    assert_eq!(s.words(), "");
    s.scan[e].locked = false;
    assert_eq!(s.words(), "動かす");
}

/// 行き先のフォルダがまだないときも、どいてもらわない
#[test]
fn an_open_file_does_not_step_aside() {
    let mut s = Set::new();
    let e = s.synced("x", Kind::File, None, "a", 11);
    s.server.insert("d".into(), There::Live(Box::new(live(node(Kind::Dir, "a", None), None))));
    let l = s.there("x");
    (l.node.name, l.node.parent, l.node.place) = ("b".into(), Some("d".into()), 2);
    s.scan[e].locked = true;
    assert_eq!(s.words(), "");
}

/// オフのフォルダ d と、その中の1件（番号 1）
fn off_one() -> Set {
    let mut s = Set::new();
    let d = s.synced("d", Kind::Dir, None, "d", 0);
    s.synced("x", Kind::File, Some(d), "a.txt", 11);
    s.off.insert("d".into(), Stage::Removing);
    s
}
/// 中の1件が、どうなるか。フォルダの行は見ない
fn off_case(change: impl FnOnce(&mut Set)) -> (String, bool) {
    let mut s = off_one();
    change(&mut s);
    let plan = s.plan();
    let of = |a: &&Act| match a {
        Act::Put { id, .. } | Act::Forget { id } | Act::Remove { id, .. } => id == "x",
        Act::Replace { id, .. } | Act::Delete { id, .. } | Act::Move { id, .. } => id == "x",
        _ => true,
    };
    (plan.acts.iter().filter(of).map(word).collect::<Vec<_>>().join(" "), plan.waiting)
}

#[test]
fn an_off_folder_removes_only_what_the_server_has() {
    let mut s = off_one();
    // 中から先に
    let plan = s.plan();
    assert_eq!(plan.acts.iter().map(word).collect::<Vec<_>>(), ["外す", "外す"]);
    assert!(matches!(&plan.acts[0], Act::Remove { id, entry: 1, old } if id == "x" && old.hash == Some(hash(11))));
    assert!(!plan.waiting && plan.cleared.is_empty());

    // 控えがない、フォルダにもない
    s.rows.clear();
    s.scan.clear();
    let plan = s.plan();
    assert!(plan.acts.is_empty() && !plan.waiting, "{plan:?}");
    assert_eq!(plan.cleared, BTreeSet::from(["d".into()]));

    // 控えがあり、フォルダにない
    assert_eq!(off_case(|s| drop(s.scan.remove(1))), ("忘れる".into(), false));

    // 直した、動かした
    assert_eq!(off_case(|s| s.edit(1, 12)), ("書く".into(), true));
    assert_eq!(off_case(|s| s.scan[1].name = Some("b.txt".into())), ("書く".into(), true));
    assert_eq!(off_case(|s| s.scan[1].up = None), ("書く".into(), true));
    assert_eq!(off_case(|s| s.scan[1].exec = Some(true)), ("書く".into(), true));
    // 送っている途中、サーバーに中身がない、控えが届いていない
    assert_eq!(off_case(|s| s.there("x").pending = true), ("".into(), true));
    assert!(!off_case(|s| s.there("x").missing = true).0.contains("外す"));
    assert!(!off_case(|s| s.rows.get_mut("x").unwrap().confirmed = false).0.contains("外す"));
    // 読んだ中身が違う
    assert!(!off_case(|s| s.scan[1].hash = Some(hash(12))).0.contains("外す"));
    // ほかの端末が直した。替えてから外す
    let newer = |s: &mut Set| {
        let l = s.there("x");
        (l.blob, l.node.content, l.node.past) = (blob(13), 2, vec![mark(&hash(11))]);
    };
    assert_eq!(off_case(newer), ("替える".into(), true));
    // 見えない、アプリの鍵のファイルがある（`locked`。一覧を作る側が付ける）
    assert_eq!(off_case(|s| s.scan[1].calm = false), ("".into(), true));
    assert_eq!(off_case(|s| s.scan[1].locked = true), ("".into(), true));
    // オフの中で名前が変わったものは、動かさずに外す
    let renamed = |s: &mut Set| {
        let l = s.there("x");
        (l.node.name, l.node.place) = ("c.txt".into(), 2);
    };
    assert_eq!(off_case(renamed), ("外す".into(), false));
}

#[test]
fn what_moved_into_an_off_folder_leaves_from_where_it_is() {
    let mut s = off_one();
    s.synced("y", Kind::File, None, "y.txt", 21);
    let l = s.there("y");
    (l.node.parent, l.node.place) = (Some("d".into()), 2);
    let plan = s.plan();
    assert_eq!(plan.acts.iter().map(word).collect::<Vec<_>>(), ["外す", "外す", "外す"]);
    assert!(plan.acts.iter().any(|a| matches!(a, Act::Remove { id, entry: 2, .. } if id == "y")));
}

#[test]
fn a_folder_stays_while_something_is_inside() {
    for (name, sort, removed) in [
        ("new.txt", Sort::File, false),
        ("link", Sort::Link, false),
        ("pipe", Sort::Other, false),
        (".DS_Store", Sort::File, true),
        (".DS_Store", Sort::Link, false),
        (".DS_Store", Sort::Dir, false),
    ] {
        let mut s = off_one();
        s.entry(Some(0), name, sort, 5);
        let plan = s.plan();
        let dir = plan.acts.iter().any(|a| matches!(a, Act::Remove { id, .. } if id == "d"));
        assert_eq!(dir, removed, "{name} {plan:?}");
        assert!(removed || plan.waiting, "{name}");
    }
    // 送らない名前のフォルダの中に、ファイルがある
    let mut s = off_one();
    let t = s.entry(Some(0), ".DS_Store", Sort::Dir, 5);
    s.entry(Some(t), "mine.txt", Sort::File, 6);
    let plan = s.plan();
    assert!(plan.waiting && !plan.acts.iter().any(|a| matches!(a, Act::Remove { id, .. } if id == "d")), "{plan:?}");
    // 中の1件が外せないうちは、フォルダも残す
    let mut s = off_one();
    s.scan[1].calm = false;
    assert_eq!(s.words(), "");
    // 中を読めないフォルダ
    let mut s = off_one();
    s.scan.truncate(1);
    s.rows.remove("x");
    s.server.remove("x");
    s.scan[0].unread = true;
    assert_eq!(s.words(), "");
}

#[test]
fn nothing_connects_after_an_off_folder_is_cleared() {
    // 控えがなく、同じ場所に同じものがある
    for (stage, want) in [(Stage::Removing, "知る 知る"), (Stage::Removed, "書く 書く")] {
        let mut s = off_one();
        s.rows.clear();
        s.scan[1].hash = Some(hash(11));
        s.off.insert("d".into(), stage);
        let plan = s.plan();
        assert_eq!(plan.acts.iter().map(word).collect::<Vec<_>>().join(" "), want, "{stage:?}");
        assert!(plan.cleared.is_empty());
        assert_eq!(plan.item[0].as_deref() == Some("d"), stage == Stage::Removing);
    }
}

#[test]
fn an_off_item_that_cannot_be_read_keeps_everything() {
    for there in [None, Some(There::Strange)] {
        let mut s = off_one();
        match there {
            None => drop(s.server.remove("d")),
            Some(t) => drop(s.server.insert("d".into(), t)),
        }
        let words = s.words();
        assert!(!words.contains("消す") && !words.contains("ごみ箱"), "{words}");
    }
    // サーバーにない件をオフにしても、何も起きない
    let mut s = off_one();
    s.off = Off::from([("none".into(), Stage::Removing)]);
    assert_eq!(s.words(), "");
    // オフの件が消えていても、中の件は外れる
    let mut s = off_one();
    s.rows.clear();
    s.scan.clear();
    s.server.insert("d".into(), There::gone("g", Some("7")));
    assert_eq!(s.words(), "");
}

#[test]
fn a_loop_of_folders_ends() {
    let mut s = off_one();
    let d2 = node(Kind::Dir, "e", Some("d"));
    s.server.insert("e".into(), There::Live(Box::new(live(d2, None))));
    s.there("d").node.parent = Some("e".into());
    let plan = s.plan();
    assert!(plan.acts.iter().all(|a| !matches!(a, Act::Delete { .. } | Act::Make { .. })), "{plan:?}");
}

#[test]
fn removing_does_not_count_as_losing_many() {
    let mut s = Set::new();
    let d = s.synced("d", Kind::Dir, None, "d", 0);
    for n in 0..40 {
        s.synced(&format!("x{n}"), Kind::File, Some(d), &format!("{n}.txt"), 100 + n);
    }
    s.off.insert("d".into(), Stage::Removing);
    let plan = s.plan();
    assert_eq!(plan.acts.len(), 41);
    assert!(s.gate.questions.is_empty());
    // 控えだけを消すのも、数えない
    s.scan.truncate(1);
    let plan = s.plan();
    assert!(plan.acts.iter().filter(|a| matches!(a, Act::Forget { .. })).count() == 40);
    assert!(s.gate.questions.is_empty());
    // 外れるものだけの控えは、フォルダが空でもおかしくない
    assert!(!eisdrive::off::remains(&s.server, &s.rows, &s.off));
    assert!(eisdrive::off::remains(&s.server, &s.rows, &Off::new()));
}

#[test]
fn deleting_the_parent_of_an_off_folder_keeps_the_hidden_part() {
    // p の中に、オフの d と、見えていた y
    let mut s = Set::new();
    let p = s.synced("p", Kind::Dir, None, "p", 0);
    s.synced("y", Kind::File, Some(p), "y.txt", 21);
    for (id, parent, kind) in [("d", "p", Kind::Dir), ("x", "d", Kind::File)] {
        let n = node(kind, id, Some(parent));
        let b = if kind == Kind::File { blob(11) } else { None };
        s.server.insert(id.into(), There::Live(Box::new(live(n, b))));
    }
    s.off.insert("d".into(), Stage::Removed);
    s.scan.clear();
    let plan = s.plan();
    assert!(plan.acts.iter().any(|a| matches!(a, Act::Delete { id, .. } if id == "y")), "{plan:?}");
    assert!(plan.acts.iter().any(|a| matches!(a, Act::Forget { id } if id == "p")), "{plan:?}");
    assert!(plan.acts.iter().all(|a| !matches!(a, Act::Delete { id, .. } if id != "y")), "{plan:?}");
}

/// オフの d、その中の e、その中の x
fn off_two() -> Set {
    let mut s = Set::new();
    let d = s.synced("d", Kind::Dir, None, "d", 0);
    let e = s.synced("e", Kind::Dir, Some(d), "e", 0);
    s.synced("x", Kind::File, Some(e), "a.txt", 11);
    s.off.insert("d".into(), Stage::Removing);
    s
}
fn removes(plan: &Plan, of: &str) -> bool {
    plan.acts.iter().any(|a| matches!(a, Act::Remove { id, .. } if id == of))
}

#[test]
fn a_deleted_folder_in_between_does_not_end_the_off_folder() {
    let mut s = off_two();
    s.server.insert("e".into(), There::gone("g", Some("7")));
    let plan = s.plan();
    assert!(removes(&plan, "x"), "{plan:?}");
    assert!(plan.acts.iter().all(|a| !matches!(a, Act::Put { .. })), "{plan:?}");
    // 消されたフォルダが手元に残れば、いつもの決まりでゴミ箱へ
    s.rows.remove("x");
    s.scan.pop();
    let plan = s.plan();
    assert!(plan.acts.iter().any(|a| matches!(a, Act::Trash { id, .. } if id == "e")), "{plan:?}");
}

#[test]
fn an_unreadable_item_in_an_off_folder_is_waited_for() {
    let mut s = off_one();
    s.server.insert("x".into(), There::Strange);
    let plan = s.plan();
    assert!(plan.waiting && !removes(&plan, "x") && !removes(&plan, "d"), "{plan:?}");
}

#[test]
fn nothing_leaves_while_a_folder_above_is_being_moved() {
    // e を、本人が外へ動かした
    let mut s = off_two();
    s.scan[1].up = None;
    let plan = s.plan();
    assert!(plan.acts.iter().any(|a| matches!(a, Act::Put { id, .. } if id == "e")), "{plan:?}");
    assert!(plan.waiting && !removes(&plan, "x"), "{plan:?}");
}

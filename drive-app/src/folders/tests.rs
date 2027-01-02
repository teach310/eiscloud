use eisdrive::Hash;
use eisdrive::node::Node;
use eisdrive::state::{Blob, Row, Rows, Spot, Stat, There};

use super::*;

fn node(kind: Kind, name: &str, parent: Option<&str>) -> Node {
    let parent = parent.map(Into::into);
    Node { kind, name: name.into(), parent, place: 1, content: 0, past: vec![], made: 5, mtime: 0, exec: false }
}
fn blob(token: u8, size: u64) -> Blob {
    Blob { file: format!("file-{token:016}"), hash: Hash::from([token; 32]), size }
}

#[derive(Default)]
struct Set {
    server: Server,
    rows: Rows,
    off: Off,
}
impl Set {
    fn live(mut self, id: &str, node: Node, blob: Option<Blob>) -> Set {
        let live = Live { node, blob, missing: false, ver: "7".into(), pending: false };
        self.server.insert(id.into(), There::Live(Box::new(live)));
        self
    }
    fn dir(self, id: &str, name: &str, parent: Option<&str>) -> Set {
        self.live(id, node(Kind::Dir, name, parent), None)
    }
    fn file(self, id: &str, parent: Option<&str>, token: u8, size: u64) -> Set {
        self.live(id, node(Kind::File, id, parent), Some(blob(token, size)))
    }
    /// 手元に置いてある
    fn here(mut self, id: &str) -> Set {
        let live = self.server.get(id).and_then(There::as_live).unwrap();
        let (node, blob) = (live.node.clone(), live.blob.clone());
        let spot = Spot { parent: node.parent.clone(), name: node.name.clone(), stat: Stat::default(), seen: 0 };
        let row = Row { node, blob, spot, mine: false, again: false, confirmed: true, sent_at: 0, fixes: (0, 0) };
        self.rows.insert(id.into(), row);
        self
    }
    fn missing(mut self, id: &str) -> Set {
        let Some(There::Live(live)) = self.server.get_mut(id) else { panic!() };
        live.missing = true;
        self
    }
    fn gone(mut self, id: &str) -> Set {
        self.server.insert(id.into(), There::Gone(None));
        self
    }
    fn off(mut self, id: &str, stage: Stage) -> Set {
        self.off.insert(id.into(), stage);
        self
    }
    fn books(self) -> Books {
        let Set { server, rows, off } = self;
        Books { server, rows, off }
    }
}
fn set() -> Set {
    Set::default()
}

/// (ID, 親, 様子, 大きさ)
fn rows(books: &Books) -> Vec<(String, Option<String>, Switch, u64)> {
    list(books).into_iter().map(|f| (f.id.to_string(), f.parent.map(|p| p.to_string()), f.switch, f.size)).collect()
}
fn row(id: &str, parent: Option<&str>, switch: Switch, size: u64) -> (String, Option<String>, Switch, u64) {
    (id.into(), parent.map(Into::into), switch, size)
}

#[test]
fn 木は_親が先で_名前の順_大きさは下のフォルダも含む() {
    let books = set()
        .dir("b", "Beta", None)
        .dir("a", "alpha", None)
        .dir("z", "zeta", Some("a"))
        .dir("y", "eta", Some("a"))
        // 同じ名前は、ID の順
        .dir("s2", "same", Some("b"))
        .dir("s1", "same", Some("b"))
        .file("f1", Some("a"), 1, 10)
        .file("f2", Some("z"), 2, 200)
        .file("f3", None, 3, 3000)
        .books();
    let on = Switch::On;
    let want = vec![
        row("a", None, on, 210),
        row("y", Some("a"), on, 0),
        row("z", Some("a"), on, 200),
        row("b", None, on, 0),
        row("s1", Some("b"), on, 0),
        row("s2", Some("b"), on, 0),
    ];
    assert_eq!(rows(&books), want);
}

#[test]
fn 様子は_オフの記録と_上のフォルダで決まる() {
    let books = set()
        .dir("a", "a", None)
        .dir("b", "b", Some("a"))
        .dir("c", "c", Some("b"))
        .dir("d", "d", None)
        .dir("e", "e", None)
        .off("a", Stage::Removed)
        // 下のフォルダの記録は、残っていても、上のオフが勝つ
        .off("c", Stage::Removing)
        .off("d", Stage::Removing)
        .books();
    let want = vec![
        row("a", None, Switch::Off, 0),
        row("b", Some("a"), Switch::UpperOff, 0),
        row("c", Some("b"), Switch::UpperOff, 0),
        row("d", None, Switch::Removing, 0),
        row("e", None, Switch::On, 0),
    ];
    assert_eq!(rows(&books), want);
}

#[test]
fn 消えたフォルダ_戻したもの_ファイルは_行にしない() {
    let books = set()
        .gone("dead")
        .off("dead", Stage::Removed)
        .dir(LOST, "lost", None)
        .dir("in", "in", Some(LOST))
        .file("f", Some("in"), 1, 5)
        .books();
    assert_eq!(rows(&books), vec![row("in", None, Switch::On, 5)]);
}

#[test]
fn 親がないもの_輪は_どこかに1回だけ出る() {
    let books = set().dir("orphan", "o", Some("nowhere")).dir("p", "p", Some("q")).dir("q", "q", Some("p")).books();
    let mut ids: Vec<String> = rows(&books).into_iter().map(|r| r.0).collect();
    ids.sort();
    assert_eq!(ids, ["orphan", "p", "q"]);
    // 輪の中のオフは、自分のせいで「上がオフ」にならない
    let books = set().dir("p", "p", Some("q")).dir("q", "q", Some("p")).off("p", Stage::Removed).books();
    assert_eq!(check(&books, "p"), Ok(()));
    assert_eq!(check(&books, "q"), Err(Refused::UpperOff));
}

#[test]
fn 切り替えてよいもの() {
    let books = set()
        .dir("a", "a", None)
        .dir("b", "b", Some("a"))
        .file("f", None, 1, 1)
        .dir(LOST, "lost", None)
        .gone("dead")
        .off("a", Stage::Removed)
        .books();
    let table = [
        ("a", Ok(())),
        ("b", Err(Refused::UpperOff)),
        ("f", Err(Refused::Gone)),
        (LOST, Err(Refused::Gone)),
        ("dead", Err(Refused::Gone)),
        ("never", Err(Refused::Gone)),
    ];
    for (id, want) in table {
        assert_eq!(check(&books, id), want, "{id}");
    }
}

#[test]
fn 要る大きさ() {
    let books = || {
        set()
            .dir("a", "a", None)
            .dir("in", "in", Some("a"))
            .dir("b", "b", None)
            .file("f1", Some("a"), 1, 10)
            .file("kept", Some("a"), 2, 20)
            .here("kept")
            .file("lost", Some("a"), 3, 40)
            .missing("lost")
            .file("f2", Some("in"), 4, 100)
            .file("f3", Some("b"), 5, 1000)
    };
    // 手元にあるもの、サーバーに中身がないものは数えない。まだ届いていないほかの分は足す
    assert_eq!(need(&books().off("a", Stage::Removed).books(), "a", &[]), 1110 + RESERVE);
    // 中のオフのフォルダは、戻しても取ってこない
    assert_eq!(need(&books().off("a", Stage::Removed).off("in", Stage::Removed).books(), "a", &[]), 1010 + RESERVE);
    // ほかのオフは、取ってこない
    assert_eq!(need(&books().off("a", Stage::Removed).off("b", Stage::Removed).books(), "a", &[]), 110 + RESERVE);
    // ほかのまとまりの分も、同じディスクに来る
    let other = set().file("g", None, 6, 7).books();
    assert_eq!(need(&books().off("a", Stage::Removed).books(), "a", &[other]), 1117 + RESERVE);
    // そのフォルダに取ってくるものがなければ、空きは要らない
    let empty = set().dir("e", "e", None).file("f", None, 1, 10).off("e", Stage::Removed).books();
    assert_eq!(need(&empty, "e", &[]), 0);
}

#[test]
fn 空きの判定() {
    let table = [
        (0, None, Ok(())),
        (0, Some(0), Ok(())),
        (10, Some(10), Ok(())),
        (10, Some(9), Err(Refused::NoSpace { need: 10, free: 9 })),
        (10, None, Err(Refused::SpaceUnknown)),
    ];
    for (need, free, want) in table {
        assert_eq!(room(need, free), want, "{need} {free:?}");
    }
}

#[test]
fn 名前は_書き出しに出ない() {
    let books = set().dir("a", "ないしょの名前", None).books();
    assert!(!format!("{:?}", list(&books)).contains("ないしょ"));
}

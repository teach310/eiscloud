use eisdrive::gate::{Answer, Health, Question, Topic};
use eisdrive_menu::{Action, Board, Picture, Reason, Row, Status, View, icon, same_items, view};
use std::collections::BTreeSet;

const REASONS: [(Reason, &str); 7] = [
    (Reason::Offline, "つながりません"),
    (Reason::Unregistered, "このパソコンの登録が外れています"),
    (Reason::ServerFull, "サーバーの置き場がいっぱいです"),
    (Reason::DiskFull, "このパソコンの置き場がいっぱいです"),
    (Reason::FolderMissing, "フォルダが見つかりません"),
    (Reason::FolderReplaced, "フォルダが別のものに替わりました"),
    (Reason::FolderEmpty, "フォルダが空になりました"),
];

fn question(no: u64, topic: Topic, ids: usize, files: usize, examples: usize) -> Question {
    Question {
        no,
        topic,
        at: 0,
        ids: (0..ids).map(|i| (i.to_string(), None)).collect(),
        files,
        bytes: 48_300_000,
        examples: (0..examples).map(|i| format!("旅行/写真 {i:03}.jpg")).collect(),
        folder: Some("旅行".into()),
    }
}

fn parts(row: &Row) -> (&str, bool, Option<Action>, &[Row]) {
    match row {
        Row::Line { text, enabled, action, children } => (text, *enabled, *action, children),
        Row::Check { text, action, .. } => (text, true, Some(*action), &[]),
        Row::Separator => ("-", false, None, &[]),
    }
}

fn texts(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(|r| parts(r).0).collect()
}

fn plain(status: Status) -> View {
    view(status, &[], &BTreeSet::new(), true)
}

fn asked(q: &Question) -> View {
    view(Status::Synced, std::slice::from_ref(q), &BTreeSet::new(), true)
}

#[test]
fn 様子ごとの行と絵と説明() {
    let v = plain(Status::Synced);
    assert_eq!(texts(&v.rows), ["同期済み", "-", "フォルダを開く", "設定…", "一時停止", "Eisdrive を終了"]);
    assert_eq!((v.picture, v.tooltip.as_str()), (Picture::Synced, "Eisdrive：同期済み"));
    assert!(!parts(&v.rows[0]).1, "様子の行は押せない");
    assert_eq!(parts(&v.rows[2]).2, Some(Action::OpenFolder));
    assert_eq!(parts(&v.rows[3]), ("設定…", true, Some(Action::Settings), &[][..]));
    assert_eq!(parts(&v.rows[4]).2, Some(Action::Pause));
    assert_eq!(parts(&v.rows[5]).2, Some(Action::Quit));

    let v = plain(Status::Sending { left: 3 });
    assert_eq!((v.picture, parts(&v.rows[0]).0), (Picture::Sending, "同期中（残り 3 件）"));
    let v = plain(Status::Sending { left: u64::MAX });
    assert_eq!(parts(&v.rows[0]).0, "同期中（残り 18,446,744,073,709,551,615 件）");

    for (reason, text) in REASONS {
        let v = plain(Status::Stopped(reason));
        assert_eq!((v.picture, parts(&v.rows[0]).0), (Picture::Stopped, format!("止まっています：{text}").as_str()));
        assert_eq!(v.tooltip, format!("Eisdrive：止まっています：{text}"));
    }
}

#[test]
fn フォルダの様子は止まる理由になる() {
    assert_eq!(Reason::of_health(Health::Good), None);
    assert_eq!(Reason::of_health(Health::Rewound), None);
    assert_eq!(Reason::of_health(Health::Missing), Some(Reason::FolderMissing));
    assert_eq!(Reason::of_health(Health::Replaced), Some(Reason::FolderReplaced));
    assert_eq!(Reason::of_health(Health::Empty), Some(Reason::FolderEmpty));
}

#[test]
fn 開けないフォルダの行は押せない() {
    let v = view(Status::Synced, &[], &BTreeSet::new(), false);
    assert!(!parts(&v.rows[2]).1);
    assert!(parts(&v.rows[4]).1 && parts(&v.rows[5]).1);
}

#[test]
fn 質問の文と答え() {
    let cases = [
        (Topic::DeletedHere, "このパソコンのフォルダから 12 件なくなりました", "なくなった", "ほかの端末でも消す", "このパソコンに戻す"),
        (Topic::DeletedThere, "ほかの端末で 12 件消されました", "消された", "このパソコンでもゴミ箱へ移す", "消さずに戻す"),
        (Topic::ChangedHere, "このパソコンで 12 件の中身が一度に変わりました", "変わった", "変わった中身を送る", "前の中身に戻す"),
    ];
    for (topic, title, done, allow, restore) in cases {
        let v = asked(&question(7, topic, 12, 10, 10));
        assert_eq!((v.picture, v.tooltip.as_str()), (Picture::Asking, "Eisdrive：答えを待っています"));
        assert_eq!(parts(&v.rows[0]).0, "答えを待っています");
        let (text, enabled, action, children) = parts(&v.rows[1]);
        assert_eq!((text, enabled, action), (title, true, None), "質問の行は、押しても答えにならない");
        let inner = texts(children);
        assert_eq!(inner[0], format!("{done} 12 件のうち、ファイルは 10 件"));
        assert_eq!(&inner[1..3], ["いちばん多いフォルダ：旅行", "大きさ：48.3 MB"]);
        assert_eq!(inner[3], "旅行/写真 000.jpg");
        assert_eq!(&inner[13..], ["-", allow, restore]);
        assert_eq!(parts(&children[14]).2, Some(Action::Answer(7, Answer::Allow)));
        assert_eq!(parts(&children[15]).2, Some(Action::Answer(7, Answer::Restore)));
        // 押せるのは、答えの2つだけ
        assert_eq!(children.iter().filter(|r| parts(r).1).count(), 2);
    }
}

#[test]
fn 答えを待つほうを優先し理由は行に出す() {
    let q = question(1, Topic::DeletedHere, 12, 12, 10);
    let v = view(Status::Stopped(Reason::Offline), std::slice::from_ref(&q), &BTreeSet::new(), true);
    assert_eq!((v.picture, parts(&v.rows[0]).0), (Picture::Asking, "止まっています：つながりません"));
    // 答えたあとは、待っていない
    let v = view(Status::Stopped(Reason::Offline), &[q], &BTreeSet::from([1]), true);
    assert_eq!(v.picture, Picture::Stopped);
    assert_eq!(parts(&v.rows[1]), ("このパソコンのフォルダから 12 件なくなりました（答えを送りました）", false, None, &[][..]));
}

#[test]
fn 答えを送った質問が残る間は_同期済みと出さない() {
    let q = question(1, Topic::DeletedHere, 12, 12, 10);
    let v = view(Status::Synced, std::slice::from_ref(&q), &BTreeSet::from([1]), true);
    assert_eq!((v.picture, v.tooltip.as_str()), (Picture::Sending, "Eisdrive：同期中"));
    assert_eq!(parts(&v.rows[0]).0, "同期中");
    // ほかに答えていない質問があれば、待っている
    let other = question(2, Topic::DeletedThere, 3, 3, 3);
    let v = view(Status::Synced, &[q, other], &BTreeSet::from([1]), true);
    assert_eq!((v.picture, parts(&v.rows[0]).0), (Picture::Asking, "答えを待っています"));
}

#[test]
fn 例がないとき_10より多いとき() {
    let none = asked(&Question { folder: None, ..question(1, Topic::DeletedHere, 3, 0, 0) });
    assert_eq!(texts(parts(&none.rows[1]).3), ["なくなった 3 件のうち、ファイルは 0 件", "-", "ほかの端末でも消す", "このパソコンに戻す"]);
    let top = asked(&Question { folder: None, ..question(1, Topic::DeletedHere, 3, 3, 3) });
    assert_eq!(texts(parts(&top.rows[1]).3)[1], "いちばん多いフォルダ：（いちばん上）");
    // 渡された例が多くても、10 まで
    let many = asked(&question(1, Topic::DeletedHere, 1_234_567, 1_234_000, 30));
    let (title, _, _, children) = parts(&many.rows[1]);
    assert_eq!(title, "このパソコンのフォルダから 1,234,567 件なくなりました");
    let inner = texts(children);
    assert_eq!(inner[0], "なくなった 1,234,567 件のうち、ファイルは 1,234,000 件");
    assert_eq!(inner[13], "ほか 1,233,990 件");
    assert_eq!(inner[14], "-");
}

#[test]
fn 長い名前は途中を省き_改行などは出さない() {
    let long = format!("旅行/{}終わり.jpg", "長".repeat(300));
    let q = Question {
        examples: vec![long, "a\nb\u{202e}c".into()],
        folder: Some("深".repeat(100)),
        ..question(1, Topic::DeletedHere, 2, 2, 0)
    };
    let v = asked(&q);
    let inner = texts(parts(&v.rows[1]).3);
    assert!(inner[1].chars().count() < 70 && inner[1].contains('…'));
    assert_eq!(inner[3].chars().count(), 48);
    assert!(inner[3].starts_with("旅行/長") && inner[3].contains('…') && inner[3].ends_with("終わり.jpg"));
    assert_eq!(inner[4], "a\u{fffd}b\u{fffd}c");
}

#[test]
fn 大きさの書き方() {
    for (bytes, text) in
        [(0, "0 バイト"), (999, "999 バイト"), (1000, "1.0 KB"), (999_999, "1.0 MB"), (5 << 30, "5.4 GB"), (u64::MAX, "18446744.1 TB")]
    {
        let v = asked(&Question { bytes, ..question(1, Topic::DeletedHere, 1, 1, 0) });
        assert_eq!(texts(parts(&v.rows[1]).3)[2], format!("大きさ：{text}"));
    }
}

#[test]
fn 質問は番号の順に1つ1行() {
    let (a, b) = (question(5, Topic::ChangedHere, 60, 60, 10), question(3, Topic::DeletedHere, 12, 12, 10));
    let mut board = Board::default();
    board.show(&[&a, &b]);
    let v = board.view(true);
    assert_eq!(v.rows.len(), 8);
    assert!(parts(&v.rows[1]).0.contains("12 件なくなりました"));
    assert!(parts(&v.rows[2]).0.contains("60 件の中身"));
}

#[test]
fn 答えは1回だけ() {
    let (a, b) = (question(1, Topic::DeletedHere, 12, 12, 10), question(2, Topic::ChangedHere, 60, 60, 10));
    let mut board = Board::default();
    board.show(&[&a, &b]);
    board.press(1, Answer::Allow);
    board.press(1, Answer::Restore);
    assert_eq!(board.view(true).picture, Picture::Asking, "もう1つが残っている");
    assert_eq!(board.answers(), [(1, Answer::Allow)]);
    assert_eq!(board.answers(), []);
    // 取り出したあとも、次に出し直すまでは受けない
    board.press(1, Answer::Restore);
    assert_eq!(board.answers(), []);
    board.press(2, Answer::Restore);
    assert_eq!(board.view(true).picture, Picture::Sending, "次の見直しまでは、そろったと言わない");
    assert_eq!(board.answers(), [(2, Answer::Restore)]);
    // 出し直しても、同じ番号は、答えを送ったまま
    board.show(&[&b]);
    assert_eq!(board.view(true).picture, Picture::Sending);
    board.press(2, Answer::Allow);
    assert_eq!(board.answers(), []);
    // 見直しで質問が消えたら、そろっている
    board.show(&[]);
    assert_eq!(board.view(true).picture, Picture::Synced);
}

#[test]
fn 答えたあとに同じ質問を出し直しても_別の答えは届かない() {
    let (a, b) = (question(1, Topic::DeletedHere, 12, 12, 10), question(2, Topic::ChangedHere, 60, 60, 10));
    // 取り出す前に出し直す
    let mut board = Board::default();
    board.show(&[&a]);
    board.press(1, Answer::Allow);
    board.show(&[&a]);
    assert!(!parts(&board.view(true).rows[1]).1, "押せないまま");
    board.press(1, Answer::Restore);
    assert_eq!(board.answers(), [(1, Answer::Allow)]);
    // 取り出したあとに出し直す
    board.show(&[&a, &b]);
    board.press(1, Answer::Restore);
    assert_eq!(board.answers(), []);
    // 番号の違う質問は押せる
    assert!(parts(&board.view(true).rows[2]).1);
    board.press(2, Answer::Restore);
    assert_eq!(board.answers(), [(2, Answer::Restore)]);
}

#[test]
fn 番号が替わったあとに前のメニューを押しても新しい質問の答えにならない() {
    let mut board = Board::default();
    board.show(&[&question(1, Topic::DeletedHere, 12, 12, 10)]);
    let old = board.view(true);
    let press = parts(parts(&old.rows[1]).3.last().unwrap()).2.unwrap();
    board.show(&[&question(2, Topic::DeletedHere, 13, 13, 10)]);
    let Action::Answer(no, answer) = press else { panic!("答えの行でない") };
    board.press(no, answer);
    board.press(no, answer);
    assert_eq!(board.answers(), [(1, Answer::Restore)]);
    assert_eq!(board.view(true).picture, Picture::Asking);
}

#[test]
fn 同じ中身なら同じ見た目() {
    let q = question(1, Topic::DeletedHere, 12, 12, 10);
    let mut board = Board::default();
    board.show(&[&q]);
    let first = board.view(true);
    board.show(&[&q]);
    assert_eq!(board.view(true), first);
}

#[test]
fn 項目の番号から動きに戻せる() {
    for action in [
        Action::Answer(0, Answer::Allow),
        Action::Answer(u64::MAX, Answer::Restore),
        Action::OpenFolder,
        Action::Settings,
        Action::Pause,
        Action::Resume,
        Action::Quit,
    ] {
        assert_eq!(Action::parse(&action.id()), Some(action));
    }
    for bad in ["", "allow:", "allow:x", "open:1", "other"] {
        assert_eq!(Action::parse(bad), None);
    }
}

#[test]
fn 五つの絵は大きさが正しく互いに違う() {
    let icons = [Picture::Synced, Picture::Sending, Picture::Stopped, Picture::Asking, Picture::Paused].map(icon::draw);
    for (i, a) in icons.iter().enumerate() {
        assert_eq!(a.len(), (icon::SIZE * icon::SIZE * 4) as usize);
        assert!(a.chunks(4).any(|p| p[3] == 255) && a.chunks(4).any(|p| p[3] == 0));
        // ふちの点は空ける
        assert_eq!(a[3], 0);
        for b in &icons[i + 1..] {
            // 形が違うと分かるくらい、多くの点が違う
            assert!(a.chunks(4).zip(b.chunks(4)).filter(|(a, b)| a[3].abs_diff(b[3]) > 128).count() > 150);
        }
    }
}

#[test]
fn ログイン時に開くは_終了の前に足す() {
    for on in [false, true] {
        let v = plain(Status::Synced).with_login(on);
        assert_eq!(texts(&v.rows), ["同期済み", "-", "フォルダを開く", "設定…", "一時停止", "ログイン時に開く", "Eisdrive を終了"]);
        assert_eq!(v.rows[5], Row::Check { text: "ログイン時に開く".into(), checked: on, action: Action::ToggleLogin });
    }
    assert_eq!(Action::parse(&Action::ToggleLogin.id()), Some(Action::ToggleLogin));
}

#[test]
fn 様子の行と印だけなら_作り直さない() {
    let rows = |status, on| plain(status).with_login(on).rows;
    let synced = rows(Status::Synced, false);
    for other in [rows(Status::Synced, true), rows(Status::Checking, false), rows(Status::Checking, true)] {
        assert!(same_items(&synced, &other), "{other:?}");
    }
    // 項目の数、質問、押せるかが替われば、作り直す
    let asking = asked(&question(1, Topic::DeletedHere, 2, 2, 2)).with_login(false).rows;
    for other in [plain(Status::Synced).rows, asking.clone(), view(Status::Synced, &[], &BTreeSet::new(), false).with_login(false).rows] {
        assert!(!same_items(&synced, &other), "{other:?}");
    }
    let answered = view(Status::Synced, &[question(1, Topic::DeletedHere, 2, 2, 2)], &BTreeSet::from([1]), true);
    assert!(!same_items(&asking, &answered.with_login(false).rows));
}

#[test]
fn 一時停止中は_質問を出さず_再開を出す() {
    let q = question(1, Topic::DeletedHere, 12, 12, 10);
    for (questions, sent) in [(vec![], vec![]), (vec![q.clone()], vec![]), (vec![q], vec![1])] {
        for folder in [true, false] {
            let v = view(Status::Paused, &questions, &sent.iter().copied().collect(), folder);
            assert_eq!(texts(&v.rows), ["一時停止中", "-", "フォルダを開く", "設定…", "再開", "Eisdrive を終了"]);
            assert_eq!((v.picture, v.tooltip.as_str()), (Picture::Paused, "Eisdrive：一時停止中"));
            assert_eq!(parts(&v.rows[2]).1, folder);
            assert_eq!(parts(&v.rows[4]), ("再開", true, Some(Action::Resume), &[][..]));
            assert!(parts(&v.rows[5]).1);
        }
    }
    let v = view(Status::Paused, &[], &BTreeSet::new(), true).with_login(true);
    assert_eq!(texts(&v.rows), ["一時停止中", "-", "フォルダを開く", "設定…", "再開", "ログイン時に開く", "Eisdrive を終了"]);
}

#[test]
fn 一時停止と再開で_項目を作り直す() {
    let (running, paused) = (plain(Status::Synced).rows, plain(Status::Paused).rows);
    assert!(!same_items(&running, &paused) && !same_items(&paused, &running));
}

#[test]
fn 再開すると_答えていない質問がまた出て押せる() {
    let q = question(1, Topic::DeletedHere, 12, 12, 10);
    let mut board = Board::default();
    board.show(&[&q]);
    board.set_status(Status::Paused);
    assert_eq!(board.view(true).rows.len(), 6);
    board.set_status(Status::Checking);
    let v = board.view(true);
    assert_eq!((v.picture, parts(&v.rows[1]).1), (Picture::Asking, true));
    board.press(1, Answer::Allow);
    assert_eq!(board.answers(), [(1, Answer::Allow)]);
}

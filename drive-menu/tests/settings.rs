use eisdrive_menu::Reason;
use eisdrive_menu::settings::{Area, Closed, Folder, Group, Key, Line, Panel, Press, Refused, Request, Row, State, Style};

fn folder(id: &str, parent: Option<&str>, state: State, size: u64) -> Folder {
    Folder { id: id.into(), parent: parent.map(Into::into), name: format!("名前 {id}"), state, size }
}

fn key(id: &str) -> Key {
    Key { group: Group::Own, id: id.into() }
}

/// 写真（旅行はオフ）と、オフの古い資料（中は上がオフ）
fn sample() -> Vec<Folder> {
    vec![
        folder("photo", None, State::On, 12_400_000_000),
        folder("trip", Some("photo"), State::Off, 8_100_000_000),
        folder("old", None, State::Removing, 2_000_000_000),
        folder("y2020", Some("old"), State::UpperOff, 1),
    ]
}

fn own(folders: Vec<Folder>) -> Vec<Area> {
    vec![Area { group: Group::Own, folders: Ok(folders) }]
}

fn shown(listing: Vec<Area>) -> Panel {
    let mut panel = Panel::default();
    panel.show();
    panel.folders(listing);
    panel
}

fn rows(panel: &Panel) -> Vec<Row> {
    panel.lines().into_iter().filter_map(|l| if let Line::Folder(r) = l { Some(r) } else { None }).collect()
}

fn row(panel: &Panel, id: &str) -> Row {
    rows(panel).into_iter().find(|r| r.key.id == id).unwrap()
}

fn ids(panel: &Panel) -> Vec<String> {
    rows(panel).into_iter().map(|r| r.key.id).collect()
}

/// 題と説明より後ろの、文字だけの行
fn texts(panel: &Panel) -> Vec<(Style, String)> {
    let lines = panel.lines().into_iter().skip(2);
    lines.filter_map(|l| if let Line::Text { style, text } = l { Some((style, text)) } else { None }).collect()
}

fn message(panel: &Panel) -> String {
    let texts = texts(panel);
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(rows(panel).is_empty());
    assert_eq!(texts[0].0, Style::Message);
    texts[0].1.clone()
}

#[test]
fn はじめは閉じて_いちばん上だけ() {
    let panel = shown(own(sample()));
    assert_eq!(ids(&panel), ["photo", "old"]);
    let photo = row(&panel, "photo");
    assert_eq!((photo.on, photo.enabled, photo.open, photo.depth), (true, true, Some(false), 0));
    assert_eq!(photo.detail, "12.4 GB");
    assert_eq!(photo.hint, Some("中にオフのフォルダがあります"));
    let old = row(&panel, "old");
    assert_eq!((old.on, old.enabled, old.hint), (false, true, None));
    assert_eq!(old.detail, "2.0 GB ・ この Mac から外しています");
    assert_eq!(texts(&panel), [(Style::Heading, "自分だけ".to_string())]);
    let head: Vec<Line> = panel.lines().into_iter().take(2).collect();
    assert!(matches!(&head[0], Line::Text { style: Style::Title, text } if text == "この Mac に置くフォルダ"));
    assert!(matches!(&head[1], Line::Text { style: Style::Description, text } if text.starts_with("オフにすると")));
}

#[test]
fn 開いた行は_一覧が届き直しても開いたまま() {
    let mut panel = shown(own(sample()));
    panel.expand(&key("photo"), true);
    panel.expand(&key("old"), true);
    assert_eq!(ids(&panel), ["photo", "trip", "old", "y2020"]);
    assert_eq!(row(&panel, "photo").hint, None);
    let trip = row(&panel, "trip");
    assert_eq!((trip.on, trip.enabled, trip.depth, trip.open), (false, true, 1, None));
    assert_eq!(trip.detail, "8.1 GB ・ サーバーにだけあります");
    let y = row(&panel, "y2020");
    assert_eq!((y.on, y.enabled), (false, false));
    assert_eq!(y.detail, "上のフォルダがオフです");

    let mut folders = sample();
    folders[0].size = 1;
    panel.folders(own(folders));
    assert_eq!(ids(&panel), ["photo", "trip", "old", "y2020"]);
    panel.expand(&key("photo"), false);
    assert_eq!(ids(&panel), ["photo", "old", "y2020"]);
}

#[test]
fn 中のオフは_何段下でも閉じた行に出る() {
    let panel = shown(own(vec![
        folder("a", None, State::On, 0),
        folder("b", Some("a"), State::On, 0),
        folder("c", Some("b"), State::Off, 0),
        folder("d", None, State::On, 0),
        folder("e", Some("d"), State::On, 0),
    ]));
    assert_eq!(row(&panel, "a").hint, Some("中にオフのフォルダがあります"));
    assert_eq!(row(&panel, "d").hint, None);
}

#[test]
fn 閉じた行の中は_開いた行の分だけ() {
    // 閉じた行の中に開いた行があっても、出さない
    let mut panel =
        shown(own(vec![folder("a", None, State::On, 0), folder("b", Some("a"), State::On, 0), folder("c", Some("b"), State::On, 0)]));
    panel.expand(&key("b"), true);
    assert_eq!(ids(&panel), ["a"]);
    panel.expand(&key("a"), true);
    assert_eq!(ids(&panel), ["a", "b", "c"]);
    // 千のフォルダを持っていても、閉じていれば1行
    let mut folders = vec![folder("top", None, State::On, 0)];
    folders.extend((0..1000).map(|i| folder(&format!("f{i}"), Some("top"), State::On, 0)));
    let panel = shown(own(folders));
    assert_eq!(ids(&panel), ["top"]);
}

#[test]
fn 字下げは深くなりすぎない() {
    let folders: Vec<Folder> =
        (0..30).map(|i| folder(&i.to_string(), (i > 0).then(|| (i - 1).to_string()).as_deref(), State::On, 0)).collect();
    let mut panel = shown(own(folders));
    for i in 0..30 {
        panel.expand(&key(&i.to_string()), true);
    }
    assert_eq!(rows(&panel).len(), 30);
    assert_eq!(rows(&panel).iter().map(|r| r.depth).max(), Some(10));
}

#[test]
fn 押したら結果が届くまで押せない() {
    let mut panel = shown(own(sample()));
    panel.expand(&key("photo"), true);
    assert_eq!(panel.press(&key("photo"), false), Some(Request { key: key("photo"), on: false }));
    let photo = row(&panel, "photo");
    assert_eq!((photo.on, photo.enabled), (false, false));
    assert_eq!(photo.detail, "12.4 GB ・ 切り替えています");
    // 中も、いっしょに押せなくなる
    assert_eq!(row(&panel, "trip").detail, "上のフォルダがオフです");
    assert_eq!(panel.press(&key("photo"), true), None);
    assert_eq!(panel.press(&key("trip"), true), None);
    // 前と同じ一覧が届いても、待ったまま
    panel.folders(own(sample()));
    assert!(!row(&panel, "photo").enabled);

    // できたら、次の一覧まで、頼んだ向き
    panel.switched(key("photo"), false, Ok(()));
    let photo = row(&panel, "photo");
    assert_eq!((photo.on, photo.enabled, photo.error), (false, true, None));
    assert_eq!(photo.detail, "12.4 GB ・ この Mac から外しています");
}

#[test]
fn できなければ元に戻して_理由をその行に出す() {
    let cases = [
        (Refused::NoSpace { need: 8_100_000_000, free: 3_000_000_000 }, "空きが足りません（要る大きさ 8.1 GB、空き 3.0 GB）"),
        (Refused::NotReady, "サーバーにつながると選べます"),
        (Refused::Gone, "このフォルダは、もうありません"),
        (Refused::UpperOff, "上のフォルダがオフなので、切り替えられません"),
        (Refused::SpaceUnknown, "ディスクの空きを調べられないので、オンにできません"),
        (Refused::Records, "この Mac の記録を読み書きできません"),
        (Refused::NotRunning, "いまは同期が動いていないので、変えられません"),
    ];
    for (why, text) in cases {
        let mut panel = shown(own(sample()));
        panel.press(&key("old"), true).unwrap();
        panel.switched(key("old"), true, Err(why));
        let old = row(&panel, "old");
        assert_eq!((old.on, old.enabled, old.error.as_deref()), (false, true, Some(text)));
        // 様子が同じ一覧が届いても、理由は残る
        panel.folders(own(sample()));
        assert!(row(&panel, "old").error.is_some());
        // もう一度押すと、消える
        panel.press(&key("old"), true).unwrap();
        assert_eq!(row(&panel, "old").error, None);
    }
}

#[test]
fn 様子が替わったら_理由は消す() {
    let mut panel = shown(own(sample()));
    panel.press(&key("old"), true).unwrap();
    panel.switched(key("old"), true, Err(Refused::SpaceUnknown));
    let mut folders = sample();
    folders[2].state = State::Off;
    panel.folders(own(folders));
    assert_eq!(row(&panel, "old").error, None);
}

#[test]
fn 押せないものは頼まない() {
    let mut panel = shown(own(sample()));
    // 見えていない行、同じ向き、ないもの
    assert_eq!(panel.press(&key("trip"), true), None);
    assert_eq!(panel.press(&key("photo"), true), None);
    assert_eq!(panel.press(&key("none"), false), None);
    assert_eq!(panel.press(&Key { group: Group::Family, id: "photo".into() }, false), None);
    panel.expand(&key("old"), true);
    assert_eq!(panel.press(&key("y2020"), true), None);
}

#[test]
fn まとめて取り込むときは_スイッチを先にする() {
    let mut panel = shown(own(sample()));
    panel.expand(&key("photo"), true);
    // 親を閉じるのが先に並んでいても、子の押し方は消えない
    let requests = panel.take(vec![Press::Expand(key("photo"), false), Press::Switch(key("trip"), true)]);
    assert_eq!(requests, [Request { key: key("trip"), on: true }]);
    assert_eq!(ids(&panel), ["photo", "old"]);
}

#[test]
fn 読み上げの名前は_開け閉めで替わる() {
    let mut panel = shown(own(sample()));
    assert_eq!(row(&panel, "photo").disclosure_label().as_deref(), Some("名前 photoの中を開く"));
    panel.expand(&key("photo"), true);
    assert_eq!(row(&panel, "photo").disclosure_label().as_deref(), Some("名前 photoの中を閉じる"));
    assert_eq!(row(&panel, "trip").disclosure_label(), None);
}

#[test]
fn 閉じたら全部捨てる() {
    let mut panel = shown(own(sample()));
    panel.expand(&key("photo"), true);
    panel.press(&key("photo"), false).unwrap();
    panel.hide();
    assert!(!panel.is_shown() && panel.lines().is_empty());
    // 閉じている間に届いたものは、持たない
    panel.folders(own(sample()));
    panel.switched(key("photo"), false, Err(Refused::Gone));
    panel.show();
    assert_eq!(message(&panel), "フォルダを読み込んでいます。");
    panel.folders(own(sample()));
    assert_eq!(ids(&panel), ["photo", "old"]);
    // 前の画面の頼みの結果は、使わない
    panel.switched(key("photo"), false, Err(Refused::Gone));
    assert_eq!((row(&panel, "photo").on, row(&panel, "photo").error), (true, None));
    // 開いているのを、もう一度開いても、そのまま
    panel.expand(&key("photo"), true);
    panel.show();
    assert_eq!(ids(&panel), ["photo", "trip", "old"]);
}

#[test]
fn 切り替えられないときは一言() {
    let cases = [
        (Closed::Paused, "一時停止中は変えられません。再開すると選べます。"),
        (Closed::NotReady, "サーバーにつながると選べます。"),
        (Closed::Records, "この Mac の記録を読み書きできないので、選べません。"),
        (Closed::Stopped(Reason::Restarting), "いまは選べません。通信をやり直すのを待っています。"),
    ];
    for (why, text) in cases {
        let closed = |group| Area { group, folders: Err(why) };
        assert_eq!(message(&shown(vec![closed(Group::Own), closed(Group::Family)])), text);
    }
    // 片方だけなら、まとまりごと
    let panel =
        shown(vec![Area { group: Group::Own, folders: Ok(sample()) }, Area { group: Group::Family, folders: Err(Closed::NotReady) }]);
    assert_eq!(ids(&panel), ["photo", "old"]);
    assert_eq!(
        texts(&panel),
        [
            (Style::Heading, "自分だけ".to_string()),
            (Style::Heading, "家族".to_string()),
            (Style::Message, "サーバーにつながると選べます。".to_string()),
        ]
    );
}

#[test]
fn フォルダがないときの一言() {
    let none = |group| Area { group, folders: Ok(Vec::new()) };
    assert!(message(&shown(vec![none(Group::Own), none(Group::Family)])).starts_with("フォルダはまだありません。"));
    let panel = shown(vec![Area { group: Group::Own, folders: Ok(sample()) }, none(Group::Family)]);
    assert_eq!(texts(&panel).last().unwrap(), &(Style::Message, "フォルダはありません。".to_string()));
}

#[test]
fn 同期が終わったら_開いても一言() {
    let mut panel = Panel::default();
    panel.stop();
    panel.show();
    assert_eq!(message(&panel), "いまは選べません。エラーで続けられません。");
    panel.folders(own(sample()));
    assert!(rows(&panel).is_empty());
}

#[test]
fn 名前の中の改行などは置き換え_debug_に出さない() {
    let mut odd = folder("a", None, State::On, 0);
    odd.name = "ひみつ\n\r\t\u{2028}\u{202e}x".into();
    let panel = shown(own(vec![odd.clone()]));
    assert_eq!(row(&panel, "a").name, "ひみつ\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}x");
    let debug = format!("{:?} {:?} {:?}", panel.lines(), odd, own(vec![odd.clone()]));
    assert!(!debug.contains("ひみつ"), "{debug}");
}

#[test]
fn 行の高さは_下の行の数で決まる() {
    let mut panel = shown(own(sample()));
    let heights = |panel: &Panel| rows(panel).into_iter().map(|r| Line::Folder(r).height()).collect::<Vec<_>>();
    assert_eq!(heights(&panel), [61, 44]);
    panel.press(&key("old"), true).unwrap();
    panel.switched(key("old"), true, Err(Refused::Gone));
    assert_eq!(heights(&panel), [61, 61]);
}

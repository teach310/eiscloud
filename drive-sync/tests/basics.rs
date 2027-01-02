//! 見直しの、1つずつの試験

mod common;

use common::*;
use eisdrive::gate::{Answer, Limits, Topic};
use eisdrive_disk::write::Journal;
use eisdrive_store::{Area, Change, Store};
use eisdrive_sync::{State, Stop, Why};
use std::collections::BTreeMap;
use std::fs;

const ONE: &[Area] = &[Area::Mine];
const M: Area = Area::Mine;

/// 2台が、同じ中身でそろっている
fn pair(files: &[(&str, &str)]) -> World {
    let mut world = World::new(2, ONE);
    for (path, text) in files {
        world.devices[0].write(M, path, text);
    }
    world.settle();
    world
}

fn same(world: &World) {
    assert_eq!(world.devices[0].shape(M), world.devices[1].shape(M));
}

#[test]
fn make_replace_move_mode_and_trash_reach_the_other_device() {
    let mut world = pair(&[("a.txt", "one"), ("dir/b.txt", "two"), ("keep", "keep")]);
    same(&world);
    assert_eq!(world.devices[1].read(M, "dir/b.txt").as_deref(), Some("two"));

    world.devices[0].write(M, "a.txt", "one, changed");
    world.settle();
    assert_eq!(world.devices[1].read(M, "a.txt").as_deref(), Some("one, changed"));

    let a = world.devices[0].folder(M);
    fs::rename(a.join("a.txt"), a.join("dir/c.txt")).unwrap();
    fs::rename(a.join("dir"), a.join("moved")).unwrap();
    world.settle();
    same(&world);
    assert_eq!(world.devices[1].read(M, "moved/c.txt").as_deref(), Some("one, changed"));

    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(a.join("moved/c.txt"), fs::Permissions::from_mode(0o700)).unwrap();
    world.settle();
    let mode = fs::metadata(world.devices[1].folder(M).join("moved/c.txt")).unwrap().permissions().mode();
    assert_ne!(mode & 0o100, 0);

    fs::remove_dir_all(a.join("moved")).unwrap();
    world.settle();
    assert_eq!(world.devices[1].shape(M).len(), 1);
    let trashed: Vec<_> = world.devices[1].files("bin").into_values().flatten().collect();
    assert!(trashed.contains(&b"two".to_vec()) && trashed.contains(&b"one, changed".to_vec()));
}

#[test]
fn swapped_names_follow() {
    let mut world = pair(&[("a", "A"), ("b", "B")]);
    let root = world.devices[0].folder(M);
    fs::rename(root.join("a"), root.join("t")).unwrap();
    fs::rename(root.join("b"), root.join("a")).unwrap();
    fs::rename(root.join("t"), root.join("b")).unwrap();
    world.settle();
    same(&world);
    assert_eq!(world.devices[1].read(M, "a").as_deref(), Some("B"));
}

#[test]
fn both_edited_keeps_both() {
    let mut world = pair(&[("a.txt", "base")]);
    world.devices[0].write(M, "a.txt", "from zero");
    world.devices[1].write(M, "a.txt", "from one!");
    world.settle();
    same(&world);
    let texts: Vec<_> = world.devices[0].shape(M).into_values().collect();
    assert!(texts.contains(&"from zero".into()) && texts.contains(&"from one!".into()), "{texts:?}");
}

#[test]
fn many_deletes_are_asked_and_agreed() {
    let mut world = World::with(2, ONE, eisdrive::gate::Limits { files: 4, few: 3, ..Default::default() });
    world.devices[0].write(M, "keep", "keep");
    for i in 0..6 {
        world.devices[0].write(M, &format!("f{i}"), &format!("text {i}"));
    }
    world.settle();
    for i in 0..6 {
        fs::remove_file(world.devices[0].folder(M).join(format!("f{i}"))).unwrap();
    }
    world.offset += 40_000;
    world.round(0);
    world.offset += 40_000;
    world.round(0);
    assert_eq!(world.devices[0].screen.borrow().shown.len(), 1);
    assert_eq!(world.devices[1].shape(M).len(), 7);
    world.settle();
    assert_eq!(world.devices[1].shape(M).len(), 1);
}

#[test]
fn unchanged_old_content_is_swept_later() {
    let mut world = pair(&[("a.txt", "one")]);
    world.devices[0].write(M, "a.txt", "two!");
    world.run(0);
    world.run(1);
    assert_eq!(world.devices[1].read(M, "a.txt").as_deref(), Some("two!"));
    let old = |w: &World| w.devices[1].files("mine/.eisdrive/old").into_values().flatten().collect::<Vec<_>>();
    assert_eq!(old(&world), vec![b"one".to_vec()]);
    world.round(1);
    assert_eq!(old(&world).len(), 1, "10分たつまで残す");
    world.offset += 700_000;
    world.round(1);
    assert!(old(&world).is_empty());
    assert_eq!(world.devices[1].shape(M).len(), 1);
}

#[test]
fn old_content_touched_later_comes_back_to_the_folder() {
    let mut world = pair(&[("dir/a.txt", "one")]);
    world.devices[0].write(M, "dir/a.txt", "two!");
    world.run(0);
    world.run(1);
    // 開いたままのアプリが、`old/` に移った前のファイルに書いた
    let dir = world.devices[1].folder(M).join(".eisdrive/old");
    let name = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    fs::write(name, "written late").unwrap();
    world.offset += 700_000;
    // 1回目で「変わっている」と分かり、次で戻す
    world.round(1);
    world.round(1);
    let shape = world.devices[1].shape(M);
    let back = shape.iter().find(|(_, t)| *t == "written late").expect("戻っている");
    assert!(back.0.starts_with("dir/a（") && back.0.ends_with(".txt"), "{}", back.0);
    world.settle();
    same(&world);
    assert!(world.devices[0].shape(M).values().any(|t| t == "written late"));
}

/// 置いたあと、控えを進める前に本人が直しても、「直した」になる
#[test]
fn edit_right_after_placing_is_sent() {
    let mut world = pair(&[]);
    world.devices[0].write(M, "a.txt", "from zero");
    world.run(0);
    let target = world.devices[1].folder(M).join("a.txt");
    let done = std::cell::Cell::new(false);
    let path = target.clone();
    world.devices[1].control.borrow_mut().meddle = Some(Box::new(move |name, _| {
        if name == "sync" && path.exists() && !done.replace(true) {
            fs::write(&path, "edited at once").unwrap();
        }
    }));
    world.round(1);
    world.devices[1].control.borrow_mut().meddle = None;
    assert_eq!(fs::read_to_string(&target).unwrap(), "edited at once");
    world.settle();
    same(&world);
    assert!(world.devices[0].shape(M).values().any(|t| t == "edited at once"));
}

/// 替える直前に本人が直したら、替えずに、次の見直しで決め直す
#[test]
fn edit_right_before_replacing_is_kept() {
    let mut world = pair(&[("a.txt", "base")]);
    world.devices[0].write(M, "a.txt", "from zero");
    world.run(0);
    let path = world.devices[1].folder(M).join("a.txt");
    let done = std::cell::Cell::new(false);
    world.devices[1].control.borrow_mut().meddle = Some(Box::new(move |name, _| {
        if name == "swap" && !done.replace(true) {
            fs::write(&path, "typed just now").unwrap();
        }
    }));
    world.round(1);
    world.devices[1].control.borrow_mut().meddle = None;
    world.settle();
    same(&world);
    let texts: Vec<_> = world.devices[0].shape(M).into_values().collect();
    assert!(texts.contains(&"typed just now".into()) && texts.contains(&"from zero".into()), "{texts:?}");
}

#[test]
fn not_adopted_folder_is_not_touched() {
    let mut world = World::new(1, ONE);
    fs::remove_dir_all(world.devices[0].folder(M).join(".eisdrive")).unwrap();
    fs::remove_dir_all(world.devices[0].base.join("state")).unwrap();
    world.devices[0].open();
    world.devices[0].write(M, "a", "a");
    let report = world.round(0);
    assert_eq!(report.folders, vec![(M, State::Stopped(Stop::NotAdopted))]);
    assert!(!world.devices[0].folder(M).join(".eisdrive").exists());
    // 印を書く前に落ちても、もう一度呼べる
    world.devices[0].control.borrow_mut().broken.insert("put_mark");
    assert!(world.devices[0].engine().adopt(M).is_err());
    world.devices[0].control.borrow_mut().broken.clear();
    world.devices[0].engine().adopt(M).unwrap();
    assert_eq!(world.round(0).folders, vec![(M, State::Running)]);
}

fn stopped(world: &mut World, stop: Stop) {
    let before = world.devices[0].shape(M);
    let report = world.round(0);
    assert_eq!(report.folders, vec![(M, State::Stopped(stop))]);
    assert_eq!(report.done, 0);
    assert_eq!(world.devices[0].shape(M), before);
    assert!(world.devices[0].nets.borrow()[0].queue.is_empty());
}

#[test]
fn stops_on_a_wrong_folder() {
    let mut world = pair(&[("a", "a")]);
    let root = world.devices[0].folder(M);
    let aside = world.base.join("aside");

    fs::rename(root.join("a"), &aside).unwrap();
    stopped(&mut world, Stop::Empty);
    fs::rename(&aside, root.join("a")).unwrap();

    fs::rename(&root, &aside).unwrap();
    stopped(&mut world, Stop::Missing);
    fs::create_dir(&root).unwrap();
    let report = world.round(0);
    assert!(matches!(report.folders[0].1, State::Stopped(Stop::Missing | Stop::Replaced)));
    fs::remove_dir(&root).unwrap();
    fs::rename(&aside, &root).unwrap();

    let mark = fs::read_to_string(root.join(".eisdrive/id")).unwrap();
    fs::write(root.join(".eisdrive/id"), "1 1\n").unwrap();
    stopped(&mut world, Stop::Replaced);
    fs::write(root.join(".eisdrive/id"), mark).unwrap();
    assert_eq!(world.round(0).folders, vec![(M, State::Running)]);
}

#[test]
fn stops_until_synced_once() {
    let mut world = World::new(1, ONE);
    world.devices[0].write(M, "a", "a");
    let now = world.now();
    let report = world.devices[0].look(now).unwrap();
    assert_eq!(report.folders, vec![(M, State::Stopped(Stop::NotReady))]);
    assert_eq!(report.done, 0);
}

#[test]
fn rewound_folder_is_compared_again() {
    let mut world = pair(&[("a", "a")]);
    let id = world.devices[0].folder(M).join(".eisdrive/id");
    let mark = fs::read_to_string(&id).unwrap();
    let (terminal, count) = mark.trim().split_once(' ').unwrap();
    fs::write(&id, format!("{terminal} {}\n", count.parse::<u64>().unwrap() + 5)).unwrap();
    let report = world.round(0);
    assert_eq!(report.folders, vec![(M, State::Running)]);
    world.settle();
    same(&world);
    assert_eq!(world.devices[0].shape(M).len(), 1);
}

#[test]
fn busy_fetch_does_not_block_others() {
    let mut world = pair(&[]);
    world.devices[0].write(M, "a", "first");
    world.devices[0].write(M, "b", "second");
    world.run(0);
    world.devices[1].nets.borrow_mut()[0].busy = 1;
    world.round(1);
    assert_eq!(world.devices[1].shape(M).len(), 1);
    world.round(1);
    assert_eq!(world.devices[1].shape(M).len(), 2);
}

#[test]
fn same_failure_is_not_repeated_at_once() {
    let mut world = pair(&[("a", "a"), ("keep", "keep")]);
    fs::remove_file(world.devices[0].folder(M).join("a")).unwrap();
    world.offset += 40_000;
    world.round(0);
    world.offset += 40_000;
    world.round(0);
    world.devices[1].control.borrow_mut().broken.insert("bin");
    let failures = |w: &mut World| w.round(1).notes.iter().filter(|n| matches!(n.why, Why::Failed(_))).count();
    world.offset += 40_000;
    assert_eq!(failures(&mut world), 1);
    assert_eq!(failures(&mut world), 0, "すぐには試さない");
    world.offset += 61_000;
    assert_eq!(failures(&mut world), 1);
    world.offset += 61_000;
    assert_eq!(failures(&mut world), 0, "間は延びる");
    // フォルダが変わったら、すぐ試す
    world.devices[1].write(M, "new", "new");
    assert_eq!(failures(&mut world), 1);
    world.devices[1].control.borrow_mut().broken.clear();
    world.settle();
    same(&world);
}

#[test]
fn moving_between_folders_waits_for_the_destination() {
    let areas = [Area::Mine, Area::Family];
    let mut world = World::new(2, &areas);
    world.devices[0].write(M, "a", "shared soon");
    world.devices[0].write(M, "keep", "keep");
    world.devices[0].write(Area::Family, "keep", "family");
    world.settle();
    let (from, to) = (world.devices[0].folder(M), world.devices[0].folder(Area::Family));
    fs::rename(from.join("a"), to.join("a")).unwrap();
    // 「家族」が止まっている間は、「自分だけ」でも消さない
    let id = to.join(".eisdrive/id");
    let mark = fs::read_to_string(&id).unwrap();
    fs::write(&id, "1 1\n").unwrap();
    for _ in 0..4 {
        world.offset += 40_000;
        world.round(0);
    }
    world.round(1);
    assert_eq!(world.devices[1].read(M, "a").as_deref(), Some("shared soon"));
    fs::write(&id, mark).unwrap();
    // 届くまでは、元を消さない
    world.offset += 40_000;
    let now = world.now();
    world.devices[0].look(now).unwrap();
    assert!(!world.devices[0].nets.borrow()[0].queue.iter().any(|op| matches!(op, Op::Delete(..))));
    world.settle();
    for d in &world.devices {
        assert_eq!(d.shape(Area::Family).values().collect::<Vec<_>>(), ["shared soon", "family"]);
        assert_eq!(d.shape(M).len(), 1);
    }
}

#[test]
fn emptied_folder_stops_instead_of_deleting() {
    let mut world = pair(&[("a", "a"), ("b", "b")]);
    for name in ["a", "b"] {
        fs::remove_file(world.devices[0].folder(M).join(name)).unwrap();
    }
    world.settle();
    assert_eq!(world.round(0).folders, vec![(M, State::Stopped(Stop::Empty))]);
    assert_eq!(world.devices[1].shape(M).len(), 2);
}

#[test]
fn stops_when_another_terminal_takes_the_folder() {
    let mut world = pair(&[("a", "a")]);
    let id = world.devices[0].folder(M).join(".eisdrive/id");
    let mark = fs::read_to_string(&id).unwrap();
    let (_, count) = mark.trim().split_once(' ').unwrap();
    world.devices[0].write(M, "a", "changed");
    // 見てから書くまでの間に、ほかの端末が印を書く
    let done = std::cell::Cell::new(false);
    let path = id.clone();
    let taken = format!("77 {count}\n");
    world.devices[0].control.borrow_mut().meddle = Some(Box::new(move |name, _| {
        if name == "scan" && !done.replace(true) {
            fs::write(&path, &taken).unwrap();
        }
    }));
    let report = world.round(0);
    world.devices[0].control.borrow_mut().meddle = None;
    assert_eq!(report.folders, vec![(M, State::Stopped(Stop::OtherTerminal))]);
    assert_eq!(report.done, 0);
    assert_eq!(world.devices[0].read(M, "a").as_deref(), Some("changed"));
}

#[test]
fn disk_error_is_retried_later() {
    let mut world = pair(&[("a", "a")]);
    world.devices[0].write(M, "a", "changed");
    world.devices[0].control.borrow_mut().broken.insert("sync");
    world.run(0);
    world.devices[0].control.borrow_mut().broken.clear();
    world.offset += 3_700_000;
    world.settle();
    same(&world);
    assert_eq!(world.devices[1].read(M, "a").as_deref(), Some("changed"));
}

/// 本人の操作のあと、2台を回す。`crash` 回目の呼び出しで落ちる。落ちたあとも、同じ所に落ち着く
fn scenario(crash: Option<(u64, bool)>) -> (u64, Vec<String>) {
    let mut world = pair(&[("a", "A"), ("b", "B"), ("dir/c", "C"), ("d", "D"), ("e", "E"), ("keep", "K")]);
    let root = world.devices[0].folder(M);
    fs::rename(root.join("a"), root.join("t")).unwrap();
    fs::rename(root.join("b"), root.join("a")).unwrap();
    fs::rename(root.join("t"), root.join("b")).unwrap();
    fs::rename(root.join("dir"), root.join("moved")).unwrap();
    fs::write(root.join("moved/c"), "C changed").unwrap();
    fs::remove_file(root.join("d")).unwrap();
    fs::create_dir(root.join("new")).unwrap();
    fs::write(root.join("new/f"), "F").unwrap();
    world.devices[1].write(M, "e", "E from one");
    world.offset += 3000;
    {
        let mut control = world.devices[1].control.borrow_mut();
        control.calls = 0;
        control.crash = crash;
    }
    world.settle();
    let calls = world.devices[1].control.borrow().calls;
    same(&world);
    let shape = world.devices[0].shape(M);
    for text in ["A", "B", "C changed", "E from one", "F", "K"] {
        assert!(shape.values().any(|t| t == text), "{crash:?}: {text} がない {shape:?}");
    }
    for d in &world.devices {
        let left = d.files("mine/.eisdrive/new");
        assert!(left.is_empty(), "{crash:?}: new/ に残った {left:?}");
    }
    let mut out: Vec<_> = shape.into_iter().map(|(path, text)| format!("{path}={text}")).collect();
    out.sort();
    (calls, out)
}

#[test]
fn crash_at_every_call() {
    let (calls, _) = scenario(None);
    assert!(calls > 20);
    for n in 1..=calls {
        for after in [false, true] {
            scenario(Some((n, after)));
        }
    }
}

/// 「一度に変わりました」に「前の中身に戻す」と答える。戻り値は、答えてからの呼び出しの数と、足りなかったもの
fn restored(crash: Option<(u64, bool)>) -> (u64, Vec<String>) {
    let limits = Limits { changed: 3, ..Limits::default() };
    let mut world = World::with(2, ONE, limits);
    let files = [("a", "A"), ("b", "B"), ("dir/c", "C"), ("keep", "K")];
    for (path, text) in files {
        world.devices[0].write(M, path, text);
    }
    world.settle();
    for (path, _) in &files[..3] {
        world.devices[1].write(M, path, "changed");
    }
    let answer = |world: &World| {
        let mut screen = world.devices[1].screen.borrow_mut();
        let answers: Vec<_> = screen.shown.iter().filter(|q| q.topic == Topic::ChangedHere).map(|q| (q.no, Answer::Restore)).collect();
        let any = !answers.is_empty();
        screen.answers = answers;
        any
    };
    world.offset += 3000;
    world.run(1);
    assert!(answer(&world), "聞かれない");
    {
        let mut control = world.devices[1].control.borrow_mut();
        control.calls = 0;
        control.crash = crash;
    }
    for _ in 0..10 {
        world.offset += 40_000;
        world.devices[1].sync();
        let now = world.now();
        world.devices[1].look(now);
        world.devices[1].sync();
        answer(&world);
    }
    let calls = world.devices[1].control.borrow().calls;
    world.settle();
    let mut lost = Vec::new();
    for (d, device) in world.devices.iter().enumerate() {
        for (path, text) in files {
            let got = device.read(M, path);
            if got.as_deref() != Some(text) {
                lost.push(format!("端末{d} {path}={got:?}"));
            }
        }
    }
    let gone = world.cloud.borrow()[0].items.values().filter(|v| v.is_none()).count();
    if gone > 0 {
        lost.push(format!("サーバーで消えた {gone} 件"));
    }
    (calls, lost)
}

#[test]
fn crash_while_restoring_changed_files() {
    let (calls, lost) = restored(None);
    assert!(calls > 20 && lost.is_empty(), "{calls} {lost:?}");
    let mut failed = Vec::new();
    for n in 1..=calls {
        for after in [false, true] {
            let (_, lost) = restored(Some((n, after)));
            if !lost.is_empty() {
                failed.push((n, after, lost));
            }
        }
    }
    assert!(failed.is_empty(), "{} 通りで失った: {failed:#?}", failed.len());
}

/// `old/` から戻す途中で回が止まっても、開き直さずに、次の見直しで続きをする
#[test]
fn a_restore_stopped_midway_is_finished_by_the_next_look() {
    let mut world = pair(&[("dir/a.txt", "one")]);
    world.devices[0].write(M, "dir/a.txt", "two!");
    world.run(0);
    world.run(1);
    let dir = world.devices[1].folder(M).join(".eisdrive/old");
    let name = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    fs::write(name, "written late").unwrap();
    world.offset += 700_000;
    world.round(1);
    world.devices[1].control.borrow_mut().records_fail = Some(("sync", ".eisdrive/old"));
    let report = world.round(1);
    assert!(report.folders.contains(&(M, State::Stopped(Stop::Records))), "{:?}", report.folders);
    world.round(1);
    let back = world.devices[1].shape(M).into_values().filter(|t| t == "written late").count();
    assert_eq!(back, 1);
    world.devices[1].engine = None;
    let store = Store::open(&world.devices[1].base.join("state")).unwrap();
    assert!(store.space(M).olds().unwrap().is_empty(), "一覧に残っている");
    assert!(store.space(M).journal().open().unwrap().is_empty(), "記録が残っている");
}

/// 消えたフォルダを作り直す書き込みが失敗した回は、控えの行を忘れない
#[test]
fn a_folder_is_not_forgotten_before_it_is_made_again() {
    let mut world = World::new(3, ONE);
    world.devices[0].write(M, "d/first", "first");
    // 残すもの。全部なくなると「空になった」と見て止まる
    world.devices[0].write(M, "keep", "keep");
    world.settle();
    // 2台目は、中に足す。3台目と1台目は、フォルダごと消す
    world.devices[1].write(M, "d/x", "x");
    for _ in 0..3 {
        let now = world.now();
        world.devices[1].look(now);
    }
    for d in [0, 2] {
        fs::remove_dir_all(world.devices[d].folder(M).join("d")).unwrap();
    }
    for _ in 0..2 {
        world.offset += 40_000;
        world.round(0);
    }
    // 消したことがサーバーに届き、足したものは、まだ届いていない
    assert_eq!(world.cloud.borrow()[0].items.values().flatten().count(), 1, "keep だけ");
    world.devices[1].sync();
    world.devices[2].control.borrow_mut().broken.insert("put");
    world.round(2);
    // 待っている間の回も
    world.round(2);
    world.devices[2].control.borrow_mut().broken.clear();
    world.offset += 100_000;
    world.run(2);
    // 忘れていると、d を作り直せず、中のものは「戻したもの」に出る
    assert_eq!(world.devices[2].read(M, "d/x").as_deref(), Some("x"), "{:?}", world.devices[2].shape(M));
    world.settle();
    assert_eq!(world.devices[0].read(M, "d/x").as_deref(), Some("x"), "{:?}", world.devices[0].shape(M));
}

/// 消すと決めたあとで、中の件がサーバーで変わったら、入っていたフォルダも消さない
#[test]
fn a_folder_stays_when_something_in_it_was_not_deleted() {
    let mut world = pair(&[("d/e/x", "x"), ("keep", "keep")]);
    fs::remove_dir_all(world.devices[0].folder(M).join("d")).unwrap();
    world.offset += 40_000;
    world.round(0);
    let x = world.cloud.borrow()[0].items.iter().find(|(_, v)| v.as_ref().is_some_and(|v| v.data.contains("\"x\""))).unwrap().0.clone();
    let nets = world.devices[0].nets.clone();
    let newer = world.cloud.borrow()[0].items[&x].clone().map(|v| Version { uid: 1_000_000, stamp: v.stamp + 1, base: Some(v.uid), ..v });
    world.devices[0].control.borrow_mut().meddle = Some(Box::new(move |name, _| {
        // 見直しのはじめの一覧のあと、消す前
        if name == "put_mark" {
            nets.borrow_mut()[0].queue.push(Op::Put(x.clone(), newer.clone().unwrap()));
        }
    }));
    world.offset += 40_000;
    world.round(0);
    let live = world.cloud.borrow()[0].items.values().flatten().count();
    assert_eq!(live, 4, "d、e、x、keep が残る");
}

/// 行き先が決まらないので、番号を付けた名前でどいてもらった直後に落ちても、その名前はサーバーへ送らない
#[test]
fn a_temporary_name_is_not_sent_after_a_crash() {
    // 1回目は、名前を変えるのもフォルダを作るのも失敗し、サーバーの新しい場所だけが控えに書かれる
    fn run(crash: Option<(u64, bool)>) -> (u64, BTreeMap<String, String>) {
        let mut world = pair(&[("a", "A"), ("b", "B")]);
        let root = world.devices[0].folder(M);
        fs::create_dir(root.join("n")).unwrap();
        fs::rename(root.join("a"), root.join("n/a")).unwrap();
        world.run(0);
        fs::rename(root.join("b"), root.join("a")).unwrap();
        world.run(0);
        world.devices[1].control.borrow_mut().broken.extend(["rename", "swap", "exchange", "make_dir"]);
        world.round(1);
        {
            let mut control = world.devices[1].control.borrow_mut();
            control.broken.clear();
            control.calls = 0;
            control.crash = crash;
        }
        world.offset += 40_000;
        world.devices[1].sync();
        let now = world.now();
        world.devices[1].look(now);
        let calls = world.devices[1].control.borrow().calls;
        world.settle();
        same(&world);
        (calls, world.devices[0].shape(M))
    }
    let (calls, want) = run(None);
    assert_eq!(want.keys().collect::<Vec<_>>(), ["a", "n/", "n/a"]);
    let mut failed = Vec::new();
    for n in 1..=calls {
        for after in [false, true] {
            let (_, got) = run(Some((n, after)));
            if got != want {
                failed.push((n, after, got));
            }
        }
    }
    assert!(failed.is_empty(), "{} 通り: {failed:#?}", failed.len());
}

/// 残った記録を片づけられなければ、そのフォルダは止める
#[test]
fn unfinished_record_stops_the_folder() {
    let mut world = pair(&[("a", "a"), ("keep", "K")]);
    world.devices[0].write(M, "a", "changed");
    world.run(0);
    // 置き換えている途中で落ちて、開き直したあとも、ゴミ箱や入れ替えができない
    world.devices[1].control.borrow_mut().broken.insert("swap");
    world.run(1);
    assert_eq!(world.devices[1].read(M, "a").as_deref(), Some("a"));
    world.devices[1].control.borrow_mut().broken.clear();
    world.offset += 3_700_000;
    world.settle();
    same(&world);
    assert_eq!(world.devices[1].read(M, "a").as_deref(), Some("changed"));
}

/// 名前を変えるフォルダの中の、別のフォルダへ移すファイルが、そのフォルダの行き先の名前を使っている（乱数の試験で見つけた）
#[test]
fn a_move_into_a_folder_inside_a_renamed_folder() {
    let mut world = pair(&[("x/d/k", "k"), ("y", "file"), ("keep", "K")]);
    let root = world.devices[1].folder(M);
    fs::rename(root.join("y"), root.join("x/d/y")).unwrap();
    world.run(1);
    fs::rename(root.join("x"), root.join("y")).unwrap();
    world.run(1);
    world.settle();
    same(&world);
    assert_eq!(world.devices[0].read(M, "y/d/y").as_deref(), Some("file"));
}

/// 「家族」で作り、届く前に「自分だけ」へ移し、これも届く前に消す（乱数の試験で見つけた）
#[test]
fn deleting_a_copy_moved_before_it_arrived_reaches_the_others() {
    let areas = [Area::Mine, Area::Family];
    let mut world = World::new(2, &areas);
    world.devices[0].write(M, "keep", "keep");
    world.devices[0].write(Area::Family, "keep", "family");
    world.settle();
    let (from, to) = (world.devices[0].folder(Area::Family), world.devices[0].folder(M));
    world.devices[0].write(Area::Family, "x", "content");
    let look = |world: &mut World| {
        for _ in 0..3 {
            world.offset += 3_000;
            let now = world.now();
            world.devices[0].look(now).unwrap();
        }
    };
    look(&mut world);
    fs::rename(from.join("x"), to.join("x")).unwrap();
    look(&mut world);
    fs::remove_file(to.join("x")).unwrap();
    world.settle();
    for d in &world.devices {
        assert_eq!((d.read(M, "x"), d.read(Area::Family, "x")), (None, None));
    }
}

const FILES: [(&str, &str); 4] = [("a", "A"), ("b", "B"), ("dir/c", "C"), ("keep", "K")];

/// 2台目が `topic` を聞いているところ。2台目だけ、3つで聞く
fn asked(topic: Topic) -> (World, u64) {
    let mut world = World::new(2, ONE);
    for (path, text) in FILES {
        world.devices[0].write(M, path, text);
    }
    world.settle();
    world.devices[1].limits = Limits { few: 3, changed: 3, ..Limits::default() };
    world.devices[1].open();
    // `DeletedThere` は1台目で、ほかは2台目で手を動かす
    let by = usize::from(topic != Topic::DeletedThere);
    let root = world.devices[by].folder(M);
    if topic == Topic::ChangedHere {
        for (path, _) in &FILES[..3] {
            world.devices[by].write(M, path, "changed");
        }
    } else {
        for name in ["a", "b"] {
            fs::remove_file(root.join(name)).unwrap();
        }
        fs::remove_dir_all(root.join("dir")).unwrap();
    }
    for _ in 0..2 {
        world.offset += 40_000;
        world.run(by);
    }
    world.run(1);
    world.offset += 130_000;
    world.run(1);
    let no = world.devices[1].screen.borrow().shown.iter().find(|q| q.topic == topic).map(|q| q.no);
    (world, no.expect("聞かれない"))
}

/// 2台目を、時間を進めながら何回か見る。出たままの質問には「戻す」と答える。戻り値は、新しく聞かれた数
fn keep_restoring(world: &mut World, no: u64) -> usize {
    let mut again = std::collections::BTreeSet::new();
    for _ in 0..12 {
        world.offset += 40_000;
        world.devices[1].sync();
        let now = world.now();
        world.devices[1].look(now);
        world.devices[1].sync();
        let mut screen = world.devices[1].screen.borrow_mut();
        again.extend(screen.shown.iter().map(|q| q.no).filter(|&n| n != no));
        let same = screen.shown.iter().any(|q| q.no == no);
        screen.answers = if same { vec![(no, Answer::Restore)] } else { Vec::new() };
    }
    again.len()
}

/// 「戻す」と答える。`crash` 回目の呼び出しで落ちるか、`fail` の呼び出しがエラーになる。
/// 戻り値は、答えてからの呼び出しの数、`fail` の名前の呼び出しの数、足りなかったもの
fn answered_restore(topic: Topic, crash: Option<(u64, bool)>, fail: Option<(&'static str, u32)>) -> (u64, u32, Vec<String>) {
    let (mut world, no) = asked(topic);
    world.devices[1].screen.borrow_mut().answers = vec![(no, Answer::Restore)];
    {
        let mut control = world.devices[1].control.borrow_mut();
        control.calls = 0;
        control.crash = crash;
        control.fail_some = fail;
    }
    let again = keep_restoring(&mut world, no);
    let (calls, named) = {
        let mut control = world.devices[1].control.borrow_mut();
        control.fail_some = None;
        (control.calls, control.named)
    };
    world.settle();
    let mut lost = Vec::new();
    if again > 0 {
        lost.push(format!("もう一度聞いた {again} 回"));
    }
    for (d, device) in world.devices.iter().enumerate() {
        for (path, text) in FILES {
            let got = device.read(M, path);
            if got.as_deref() != Some(text) {
                lost.push(format!("端末{d} {path}={got:?}"));
            }
        }
    }
    let gone = world.cloud.borrow()[0].items.values().filter(|v| v.is_none()).count();
    if gone > 0 {
        lost.push(format!("サーバーで消えた {gone} 件"));
    }
    (calls, named, lost)
}

/// `names` のそれぞれで、はじめの4回のうちの、どの組み合わせがエラーになっても戻る
fn some_calls_fail(topic: Topic, names: &[&'static str]) {
    let (mut tried, mut failed) = (0, Vec::new());
    for &name in names {
        let (_, named, lost) = answered_restore(topic, None, Some((name, 0)));
        assert!(named > 0 && lost.is_empty(), "{name} {named} {lost:?}");
        for mask in 1..1 << named.min(4) {
            tried += 1;
            let (.., lost) = answered_restore(topic, None, Some((name, mask)));
            if !lost.is_empty() {
                failed.push((name, mask, lost));
            }
        }
    }
    assert!(failed.is_empty(), "{tried} 通り中 {} 通りで失った: {failed:#?}", failed.len());
}

fn every_call_crashes(topic: Topic) {
    let (calls, _, lost) = answered_restore(topic, None, None);
    assert!(calls > 20 && lost.is_empty(), "{calls} {lost:?}");
    let mut failed = Vec::new();
    for n in 1..=calls {
        for after in [false, true] {
            let (.., lost) = answered_restore(topic, Some((n, after)), None);
            if !lost.is_empty() {
                failed.push((n, after, lost));
            }
        }
    }
    assert!(failed.is_empty(), "{} 通り中 {} 通りで失った: {failed:#?}", calls * 2, failed.len());
}

#[test]
fn a_restore_of_files_deleted_there_survives_failed_writes() {
    some_calls_fail(Topic::DeletedThere, &["version", "upload", "put"]);
}

#[test]
fn crash_while_restoring_files_deleted_there() {
    every_call_crashes(Topic::DeletedThere);
}

#[test]
fn a_restore_of_files_deleted_here_survives_failed_writes() {
    some_calls_fail(Topic::DeletedHere, &["fetch"]);
}

#[test]
fn crash_while_restoring_files_deleted_here() {
    every_call_crashes(Topic::DeletedHere);
}

#[test]
fn a_restore_of_changed_files_survives_failed_writes() {
    some_calls_fail(Topic::ChangedHere, &["fetch", "bin"]);
}

/// 戻し終わったあとに、同じことがもう一度起きたら、前の答えは使わずに聞く
#[test]
fn an_answer_is_not_used_for_a_later_change() {
    for topic in [Topic::DeletedThere, Topic::DeletedHere, Topic::ChangedHere] {
        let (mut world, no) = asked(topic);
        world.devices[1].screen.borrow_mut().answers = vec![(no, Answer::Restore)];
        assert_eq!(keep_restoring(&mut world, no), 0);
        world.settle();
        let by = usize::from(topic != Topic::DeletedThere);
        for (path, _) in &FILES[..3] {
            match topic {
                Topic::ChangedHere => world.devices[by].write(M, path, "changed"),
                _ => fs::remove_file(world.devices[by].folder(M).join(path)).unwrap(),
            }
        }
        // 1時間の合計に、前の分を入れない
        world.offset += 3_700_000;
        for _ in 0..2 {
            world.offset += 40_000;
            world.run(by);
        }
        world.run(1);
        world.offset += 130_000;
        world.run(1);
        let asked: Vec<Topic> = world.devices[1].screen.borrow().shown.iter().map(|q| q.topic).collect();
        assert_eq!(asked, [topic]);
    }
}

/// `写真/a.txt`（"three"）を `c/a.txt` の上へ動かして送った端末1。`写真/a.txt` の削除は、2分待つので、行が残る
fn moved_over() -> World {
    let mut world = pair(&[("写真/a.txt", "three"), ("c/a.txt", "one!!!!")]);
    let one = world.devices[1].folder(M);
    fs::rename(one.join("写真/a.txt"), one.join("c/a.txt")).unwrap();
    world.run(1);
    world
}

/// 端末1の本人が、`c/a.txt` を `c/d` にして、`c/a.txt` を新しく作る
fn rename_and_make_again(world: &mut World) {
    let one = world.devices[1].folder(M);
    fs::rename(one.join("c/a.txt"), one.join("c/d")).unwrap();
    fs::write(one.join("c/a.txt"), "brand new").unwrap();
    world.settle();
    same(world);
    assert_eq!(world.devices[1].read(M, "c/d").as_deref(), Some("three"));
    assert_eq!(world.devices[1].read(M, "c/a.txt").as_deref(), Some("brand new"));
}

#[test]
fn a_file_moved_over_another_is_not_taken_for_the_old_item() {
    let mut world = moved_over();
    world.devices[0].write(M, "写真/a.txt", "P edited on 0");
    world.run(0);
    rename_and_make_again(&mut world);
    assert_eq!(world.devices[1].read(M, "写真/a.txt").as_deref(), Some("P edited on 0"));
}

#[test]
fn a_file_moved_over_another_stays_without_the_other_edit() {
    let mut world = moved_over();
    rename_and_make_again(&mut world);
    assert_eq!(world.devices[1].read(M, "写真/a.txt"), None);
}

/// 2つのフォルダをまたいで上へ動かしても、同じ（古い行と新しい行が、別のまとまりにある）
#[test]
fn a_file_moved_over_one_in_the_other_folder_is_not_taken_for_the_old_item() {
    let areas = [Area::Mine, Area::Family];
    let mut world = World::new(2, &areas);
    world.devices[0].write(M, "a.txt", "three");
    world.devices[0].write(Area::Family, "b.txt", "one!!!!");
    world.settle();
    let (mine, family) = (world.devices[1].folder(M), world.devices[1].folder(Area::Family));
    fs::rename(mine.join("a.txt"), family.join("b.txt")).unwrap();
    world.run(1);
    world.devices[0].write(M, "a.txt", "P edited on 0");
    world.run(0);
    fs::rename(family.join("b.txt"), mine.join("d")).unwrap();
    fs::write(family.join("b.txt"), "brand new").unwrap();
    world.settle();
    for d in &world.devices {
        assert_eq!(d.read(M, "d").as_deref(), Some("three"));
        assert_eq!(d.read(M, "a.txt").as_deref(), Some("P edited on 0"));
        assert_eq!(d.read(Area::Family, "b.txt").as_deref(), Some("brand new"));
    }
}

/// 記録の、`area` のフォルダのいちばん上にある `name` の行
fn row_of(world: &mut World, area: Area, name: &str) -> (String, eisdrive::state::Row) {
    let device = &mut world.devices[0];
    device.engine = None;
    let rows = Store::open(&device.base.join("state")).unwrap().space(area).rows().unwrap();
    device.open();
    rows.into_iter().find(|(_, r)| r.spot.name == name).unwrap()
}

/// 番号はディスクごと。別のディスクのフォルダの行が、たまたま同じ番号でも、名前の変更を追いかける
#[test]
fn the_same_number_on_another_disk_does_not_break_a_rename() {
    let mut world = World::new(1, &[Area::Mine, Area::Family]);
    // 空のうちに、「家族」を別のディスクとして使い始め直す
    let device = &mut world.devices[0];
    fs::remove_file(device.folder(Area::Family).join(".eisdrive/id")).unwrap();
    device.other_disk = Some(Area::Family);
    device.open();
    device.engine().adopt(Area::Family).unwrap();
    world.devices[0].write(M, "a.txt", "mine");
    world.devices[0].write(Area::Family, "b.txt", "family");
    world.settle();
    let (id, mine) = row_of(&mut world, M, "a.txt");
    let (other, mut family) = row_of(&mut world, Area::Family, "b.txt");
    (family.spot.stat.ino, family.spot.stat.ctime) = (mine.spot.stat.ino, mine.spot.stat.ctime + 60_000);
    let device = &mut world.devices[0];
    device.engine = None;
    let store = Store::open(&device.base.join("state")).unwrap();
    let put = [(other, family)];
    store.space(Area::Family).apply(&Change { put: &put, ..Change::default() }).unwrap();
    drop(store);
    device.open();
    let root = world.devices[0].folder(M);
    fs::rename(root.join("a.txt"), root.join("c.txt")).unwrap();
    world.settle();
    assert_eq!(row_of(&mut world, M, "c.txt").0, id);
}

/// 写して上書きした場合。番号の主張がないので、中身で古い行に結び付けないこと
#[test]
fn a_file_copied_over_another_is_not_taken_for_the_old_item() {
    let mut world = pair(&[("写真/a.txt", "three"), ("c/a.txt", "one!!!!")]);
    let one = world.devices[1].folder(M);
    fs::write(one.join("c/a.txt"), fs::read(one.join("写真/a.txt")).unwrap()).unwrap();
    world.run(1);
    fs::remove_file(one.join("写真/a.txt")).unwrap();
    world.run(1);
    world.devices[0].write(M, "写真/a.txt", "P edited on 0");
    world.run(0);
    rename_and_make_again(&mut world);
    assert_eq!(world.devices[1].read(M, "写真/a.txt").as_deref(), Some("P edited on 0"));
}

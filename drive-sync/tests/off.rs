//! フォルダのオフとオン。

mod common;

use common::*;
use eisdrive::Id;
use eisdrive::off::Stage;
use eisdrive::state::There;
use eisdrive::tree::LOST;
use eisdrive_store::Area;
use eisdrive_sync::{OffError, State, Stop};
use std::fs;

const AREA: Area = Area::Mine;

/// `f/a.txt`、`f/sub/b.txt` を置いて、そろえる
fn world(count: usize) -> World {
    let mut world = World::new(count, &[AREA]);
    world.devices[0].write(AREA, "f/a.txt", "a");
    world.devices[0].write(AREA, "f/sub/b.txt", "b");
    world.settle();
    world
}

fn id(device: &Device, name: &str) -> Id {
    let server = device.nets.borrow()[0].server();
    let mut found = server.iter().filter(|(_, t)| There::as_live(t).is_some_and(|l| l.node.name == name));
    found.next().expect("ある").0.clone()
}

/// サーバーの件と、その版
fn cloud(world: &World) -> Vec<(Id, Option<i64>)> {
    world.cloud.borrow()[0].items.iter().map(|(id, v)| (id.clone(), v.as_ref().map(|v| v.uid))).collect()
}

fn names(device: &Device) -> Vec<String> {
    device.shape(AREA).into_keys().collect()
}

#[test]
fn a_folder_turned_off_leaves_this_device_only_and_comes_back() {
    let mut world = world(2);
    let (before, shape) = (cloud(&world), world.devices[0].shape(AREA));
    let f = id(&world.devices[0], "f");
    world.devices[0].engine().turn_off(AREA, &f).unwrap();
    world.settle();
    assert!(names(&world.devices[0]).is_empty(), "{:?}", names(&world.devices[0]));
    assert_eq!(world.devices[1].shape(AREA), shape);
    assert_eq!(cloud(&world), before);
    assert_eq!(world.devices[0].engine().off(AREA).unwrap().get(&f), Some(&Stage::Removed));
    assert!(world.devices[0].files("mine/.eisdrive/old").is_empty());

    world.devices[0].engine().turn_on(AREA, &f).unwrap();
    world.settle();
    assert_eq!(world.devices[0].shape(AREA), shape);
    assert_eq!(cloud(&world), before);
}

#[test]
fn only_live_folders_can_be_turned_off() {
    let mut world = world(1);
    let file = id(&world.devices[0], "a.txt");
    let engine = world.devices[0].engine();
    for refused in ["", LOST, "unknown", &file] {
        assert!(matches!(engine.turn_off(AREA, refused), Err(OffError::NotFolder)), "{refused}");
    }
    engine.turn_on(AREA, "unknown").unwrap();
    assert!(engine.off(AREA).unwrap().is_empty());
}

/// 手元で先に消して空になっても、控えに残るのが外れるものだけなら止めない。サーバーの姿がなければ、止めたまま
#[test]
fn an_empty_folder_is_fine_when_only_outside_items_are_left() {
    let mut world = world(1);
    let before = cloud(&world);
    let f = id(&world.devices[0], "f");
    world.devices[0].engine().turn_off(AREA, &f).unwrap();
    fs::remove_dir_all(world.devices[0].folder(AREA).join("f")).unwrap();

    world.devices[0].nets.borrow_mut()[0].ready = false;
    let now = world.now();
    let report = world.devices[0].look(now).unwrap();
    assert_eq!(report.folders, [(AREA, State::Stopped(Stop::Empty))]);

    let report = world.round(0);
    assert_eq!(report.folders, [(AREA, State::Running)]);
    world.settle();
    assert_eq!(cloud(&world), before);
}

#[test]
fn a_folder_with_something_unsynced_waits() {
    let mut world = world(1);
    let f = id(&world.devices[0], "f");
    let folder = world.devices[0].folder(AREA).join("f");
    fs::write(folder.join(".DS_Store"), "junk").unwrap();
    std::os::unix::fs::symlink("a.txt", folder.join("sub/link")).unwrap();
    let before = cloud(&world);
    world.devices[0].engine().turn_off(AREA, &f).unwrap();
    world.settle();
    assert!(!folder.join("a.txt").exists() && !folder.join("sub/b.txt").exists());
    assert!(folder.join("sub/link").symlink_metadata().is_ok());
    assert_eq!(cloud(&world), before);

    fs::remove_file(folder.join("sub/link")).unwrap();
    world.settle();
    assert!(!folder.exists(), "{:?}", names(&world.devices[0]));
    assert_eq!(cloud(&world), before);
}

/// 外したあとに、開いたままのアプリが書いた分は、フォルダに戻る
#[test]
fn what_is_written_after_setting_aside_comes_back() {
    let mut world = world(1);
    let f = id(&world.devices[0], "f");
    world.devices[0].engine().turn_off(AREA, &f).unwrap();
    for _ in 0..3 {
        world.round(0);
    }
    let old = world.devices[0].folder(AREA).join(".eisdrive/old");
    let file = fs::read_dir(&old).unwrap().flatten().map(|e| e.path()).find(|p| fs::read_to_string(p).unwrap() == "a");
    fs::write(file.expect("old/ にある"), "edited").unwrap();
    world.settle();
    let shape = world.devices[0].shape(AREA);
    assert!(shape.values().any(|t| t == "edited"), "{shape:?}");
}

/// どの呼び出しで落ちても、開き直せば、外し終わる。サーバーは変わらず、オンに戻せば元どおり
#[test]
fn a_crash_at_any_call_while_turning_off_is_recovered() {
    // 呼び出しのあとで落ちるのは、次の呼び出しの前で落ちるのと同じ
    for n in 1.. {
        let mut world = world(1);
        let (before, shape) = (cloud(&world), world.devices[0].shape(AREA));
        let f = id(&world.devices[0], "f");
        world.devices[0].engine().turn_off(AREA, &f).unwrap();
        {
            let mut control = world.devices[0].control.borrow_mut();
            control.crash = Some((control.calls + n, false));
        }
        let mut crashed = false;
        for _ in 0..4 {
            let now = world.now();
            crashed |= world.devices[0].look(now).is_none();
        }
        world.devices[0].control.borrow_mut().crash = None;
        world.settle();
        assert!(names(&world.devices[0]).is_empty(), "{n}: {:?}", names(&world.devices[0]));
        assert_eq!(cloud(&world), before, "{n}");

        world.devices[0].engine().turn_on(AREA, &f).unwrap();
        world.settle();
        assert_eq!(world.devices[0].shape(AREA), shape, "{n}");
        if !crashed {
            break;
        }
    }
}

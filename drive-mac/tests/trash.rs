//! 本物のゴミ箱に移すので、ふつうの `cargo test` では動かない。
//! `drive-mac/tests/on-image.sh` が、小さなディスクイメージを作り、その中だけで動かす。
//!
//! 守ること：移すのは、試験が自分で作ったものだけ。ゴミ箱の一覧を取らない、探さない、空にしない。
//! 消すのは、`put` が返した道だけ（ここでは消さない。イメージごと消える）。

#![cfg(target_os = "macos")]

mod common;

use common::Temp;
use eisdrive::ports::Bin;
use eisdrive_mac::TrashBin;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

/// ディスクイメージの上でなければ、止める
fn image() -> Temp {
    let temp = Temp::new();
    let home = std::env::var_os("HOME").expect("HOME");
    let dev = |p: &Path| fs::metadata(p).unwrap().dev();
    assert!(
        std::env::var_os("EISDRIVE_TRASH_IMAGE").is_some()
            && dev(temp.path()) != dev(Path::new(&home))
            && dev(temp.path()) != dev(Path::new("/")),
        "run drive-mac/tests/on-image.sh"
    );
    temp
}

fn put(path: &Path) -> PathBuf {
    let moved = TrashBin.put(path).unwrap_or_else(|e| panic!("{e} (dir: {})", path.is_dir()));
    assert!(fs::symlink_metadata(path).is_err(), "still there");
    assert_ne!(moved, path);
    moved
}

fn chflags(flag: &str, path: &Path) {
    let status = Command::new("/usr/bin/chflags").arg(flag).arg(path).status().unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "moves to the trash"]
fn files_and_folders() {
    let temp = image();
    let file = temp.path().join("file.txt");
    fs::write(&file, "file").unwrap();
    assert_eq!(fs::read(put(&file)).unwrap(), b"file");

    let dir = temp.path().join("dir");
    fs::create_dir_all(dir.join("in")).unwrap();
    fs::write(dir.join("in/f"), "inside").unwrap();
    assert_eq!(fs::read(put(&dir).join("in/f")).unwrap(), b"inside");
}

#[test]
#[ignore = "moves to the trash"]
fn japanese_names_and_the_same_name_twice() {
    let temp = image();
    let name = temp.path().join("日本語の 書類 #1?%.txt");
    fs::write(&name, "one").unwrap();
    let first = put(&name);
    fs::write(&name, "two").unwrap();
    let second = put(&name);
    assert_ne!(first, second);
    assert_eq!(fs::read(first).unwrap(), b"one");
    assert_eq!(fs::read(second).unwrap(), b"two");

    // 作るのは「か＋濁点」、頼むのは「が」
    let made = temp.path().join("\u{304b}\u{3099}.txt");
    fs::write(&made, "nfd").unwrap();
    let moved = put(&temp.path().join("\u{304c}.txt"));
    assert_eq!(fs::read(moved).unwrap(), b"nfd");
    assert!(fs::symlink_metadata(made).is_err());
}

#[test]
#[ignore = "moves to the trash"]
fn what_cannot_move_stays() {
    let temp = image();
    let locked = temp.path().join("locked");
    fs::write(&locked, "locked").unwrap();
    chflags("uchg", &locked);
    let result = TrashBin.put(&locked);
    let kept = fs::read(&locked);
    chflags("nouchg", &locked);
    assert!(result.is_err());
    assert_eq!(kept.unwrap(), b"locked");

    let dir = temp.path().join("read-only");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("f"), "kept").unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let result = TrashBin.put(&dir.join("f"));
    let kept = fs::read(dir.join("f"));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.is_err());
    assert_eq!(kept.unwrap(), b"kept");
}

#[test]
#[ignore = "moves to the trash"]
fn refused_before_asking_the_os() {
    let temp = image();
    let refused = |path: &Path| TrashBin.put(path).unwrap_err().kind();
    let file = temp.path().join("f");
    fs::write(&file, "f").unwrap();
    let dir = temp.path().join("d");
    fs::create_dir(&dir).unwrap();
    symlink(&file, temp.path().join("to-file")).unwrap();
    symlink(&dir, temp.path().join("to-dir")).unwrap();
    symlink("nowhere", temp.path().join("broken")).unwrap();
    for link in ["to-file", "to-dir", "to-dir/", "to-dir/.", "broken"] {
        let path = temp.path().join(link);
        assert_eq!(refused(&path), ErrorKind::InvalidInput, "{link}");
    }
    assert_eq!(refused(Path::new("relative")), ErrorKind::InvalidInput);
    assert_eq!(refused(Path::new("/")), ErrorKind::InvalidInput);
    assert_eq!(refused(&dir.join("..")), ErrorKind::InvalidInput);
    let odd = temp.path().join(OsStr::from_bytes(b"\xff"));
    assert_eq!(refused(&odd), ErrorKind::InvalidInput);
    assert_eq!(refused(&temp.path().join("none")), ErrorKind::NotFound);
    assert!(file.exists() && dir.exists());
}

#[test]
#[ignore = "moves to the trash"]
fn from_a_thread_that_is_not_the_main_one() {
    let temp = image();
    let file = temp.path().join("f");
    fs::write(&file, "thread").unwrap();
    let moved = std::thread::spawn(move || put(&file)).join().unwrap();
    assert_eq!(fs::read(moved).unwrap(), b"thread");
}

//! 名前の決まり。`names/cases.json` の例は、TypeScript 版を作るときにも使う。

#[path = "../../server/src/json.rs"]
#[allow(dead_code)]
mod json;

use eisdrive::name::*;
use json::Raw;
use std::collections::HashSet;

fn cases(kind: &str) -> Vec<Raw<'static>> {
    Raw::parse(include_str!("../names/cases.json")).unwrap().object().unwrap().get(kind).unwrap().array(1000).unwrap()
}
fn texts(raw: Raw) -> Vec<String> {
    raw.array(100).unwrap().iter().map(|r| r.string().unwrap().into_owned()).collect()
}

#[test]
fn same_and_different_names() {
    for pair in cases("same").into_iter().map(texts) {
        assert_eq!(key(&pair[0]), key(&pair[1]), "{pair:?}");
    }
    for pair in cases("different").into_iter().map(texts) {
        assert_ne!(key(&pair[0]), key(&pair[1]), "{pair:?}");
    }
    for pair in cases("normal").into_iter().map(texts) {
        assert_eq!(normal(&pair[0]), pair[1]);
        assert_eq!(normal(&pair[1]), pair[1]);
    }
}

#[test]
fn names_on_each_disk() {
    for c in cases("disk").into_iter().map(texts) {
        let os = match c[0].as_str() {
            "windows" => Os::Windows,
            "mac" => Os::Mac,
            _ => Os::Linux,
        };
        assert_eq!(on_disk(&c[1], os, "id"), c[2], "{c:?}");
        // 別名にしても、同じ名前とみなす。別名は、それ以上変わらない
        if !["", ".", ".."].contains(&c[1].as_str()) {
            assert_eq!(key(&c[1]), key(&c[2]), "{c:?}");
        }
        assert_eq!(on_disk(&c[2], os, "id"), c[2]);
    }
}

#[test]
fn ignored_names() {
    let list = |kind| cases(kind).into_iter().map(|r| r.string().unwrap().into_owned()).collect::<Vec<_>>();
    list("ignored").iter().for_each(|n| assert!(ignored(n), "{n:?}"));
    list("sent").iter().for_each(|n| assert!(!ignored(n), "{n:?}"));
}

#[test]
fn numbers_and_conflicts() {
    for c in cases("numbered") {
        let c = c.array(3).unwrap();
        let taken: HashSet<String> = texts(c[1]).iter().map(|n| key(n)).collect();
        assert_eq!(numbered(&c[0].string().unwrap(), |k| taken.contains(k)), c[2].string().unwrap());
    }
    // 2026-12-29 14:03
    let at = 1_798_552_980_000;
    assert_eq!(conflict("資料.txt", "ノート", at, |_| false), "資料（ノート の変更 12-29 14.03）.txt");
    assert_eq!(conflict("資料.txt", "a/b:c", at, |_| false), "資料（a／b：c の変更 12-29 14.03）.txt");
    let first = key("資料（ノート の変更 12-29 14.03）.txt");
    assert_eq!(conflict("資料.txt", "ノート", at, |k| k == first), "資料（ノート の変更 12-29 14.03） (2).txt");
    assert!(conflict("a", "x", 951_782_400_000, |_| false).contains("02-29"), "うるう日");
    assert!(conflict("a", "x", 1_767_225_599_999, |_| false).contains("12-31 23.59"));
}

#[test]
fn long_names_are_cut_on_disk_only() {
    let long = format!("{}.txt", "あ".repeat(200));
    for os in [Os::Mac, Os::Windows, Os::Linux] {
        let name = on_disk(&long, os, "0123456789abcdef");
        assert!(fits(&name, os) && name.ends_with(".txt"));
        assert_eq!(name == long, os == Os::Windows);
        assert_ne!(name, if os == Os::Windows { String::new() } else { on_disk(&long, os, "fedcba9876543210") });
    }
    assert!(fits(&numbered(&"い".repeat(85), |_| false), Os::Linux));
    assert!(fits(&conflict(&"い".repeat(85), &"長".repeat(80), 0, |_| false), Os::Linux));
}

/// 全部の文字で、もう一度かけても変わらない
#[test]
fn rules_settle_for_every_character() {
    for c in ('\0'..=char::MAX).filter(|c| (*c as u32) < 0x3_2000 || (*c as u32) > 0xE_0000 && (*c as u32) < 0xE_0200) {
        for name in [format!("{c}"), format!("x{c}"), format!("{c}\u{3099}\u{345}")] {
            let k = key(&name);
            assert_eq!(key(&k), k, "{name:?}");
            assert_eq!(key(&normal(&name)), k, "{name:?}");
            assert_eq!(normal(&normal(&name)), normal(&name));
            let disk = on_disk(&name, Os::Windows, "id");
            assert_eq!(on_disk(&disk, Os::Windows, "id"), disk);
            assert!(!disk.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*', '\0']) && !disk.ends_with(['.', ' ']));
        }
    }
}

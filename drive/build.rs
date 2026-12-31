//! `names/fold.txt` を、文字の順に並べた固定の表にする。引くときは二分探索
use std::fmt::Write;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=names/fold.txt");
    let text = std::fs::read_to_string("names/fold.txt").expect("names/fold.txt が読めない");
    let mut rows: Vec<(char, [char; 3])> = text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'))
        .map(|(at, line)| {
            let no = at + 1;
            let hex = |s: &str| {
                u32::from_str_radix(s, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .unwrap_or_else(|| panic!("names/fold.txt の {no} 行目：文字の番号（16進）でない"))
            };
            let mut all = line.split(' ').map(hex);
            let from = all.next().expect("split は1つ以上返す");
            let mut to = ['\0'; 3];
            for (i, c) in all.enumerate() {
                assert!(i < to.len(), "names/fold.txt の {no} 行目：右の文字が多すぎる");
                assert!(c != '\0', "names/fold.txt の {no} 行目：右に NUL は置けない（余りの印）");
                to[i] = c;
            }
            assert!(to[0] != '\0', "names/fold.txt の {no} 行目：右の文字がない");
            (from, to)
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    assert!(rows.windows(2).all(|w| w[0].0 != w[1].0), "左の文字が重なっている");
    let mut out = String::from("&[\n");
    for (from, to) in rows {
        writeln!(out, "({from:?}, {to:?}),").expect("文字列に書く");
    }
    out.push_str("]\n");
    let dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    std::fs::write(format!("{dir}/fold.rs"), out).expect("表を書けない");
}

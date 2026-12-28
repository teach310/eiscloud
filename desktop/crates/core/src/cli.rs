//! 画面を出さずに、1つだけ試すための入口。`<アプリ> tool ...`

use std::path::Path;
use std::time::Instant;

use crate::{autostart, bench, icon, keychain, names, place, scan, trashcan};

/// `tool` で始まっていれば、試して終わる
pub fn run() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if args.first() != Some(&"tool") {
        return false;
    }
    match args[1..] {
        ["build"] => println!("{}", crate::BUILD_TAG),
        ["keychain", what] => println!("{}", keychain::run(what, false)),
        // 許可の窓が出ることがある。オーナーの手順だけで使う
        ["keychain-ask", what] => println!("{}", keychain::run(what, true)),
        ["autostart", way, what] => println!("{}", autostart::run(way, what)),
        ["trash", path] => println!("{:?}", trashcan::put(Path::new(path))),
        ["bench", times] => report(bench::run(times.parse().unwrap_or(10))),
        ["bench-many", files] => report(bench::many(files.parse().unwrap_or(10_000))),
        ["bench-large", mb] => report(bench::large(mb.parse().unwrap_or(1024))),
        ["soak", seconds] => report(bench::soak(seconds.parse().unwrap_or(3600))),
        ["names"] => report(names::run()),
        ["keep"] => report(keep()),
        ["compare"] => report(compare()),
        ["icon", key] => {
            if let Some(status) = icon::Status::from_key(key) {
                for row in icon::draw(status).chunks(icon::SIZE as usize * 4) {
                    println!("{}", row.chunks(4).map(|p| if p[3] > 127 { "##" } else { "  " }).collect::<String>());
                }
            }
        }
        _ => println!("使い方は desktop/README.md"),
    }
    true
}

fn report(result: std::io::Result<()>) {
    if let Err(e) = result {
        println!("失敗 {e}");
    }
}

/// いまの中身を控える
fn keep() -> std::io::Result<()> {
    place::ready()?;
    let start = Instant::now();
    let now = scan::scan(&place::watched())?;
    println!("{} 件を {:.1}ms で見た", now.len(), start.elapsed().as_secs_f64() * 1000.0);
    std::fs::write(place::state().join("snapshot.tsv"), scan::write(&now))
}

/// 控えてからの変化を出す
fn compare() -> std::io::Result<()> {
    let old = scan::read(&std::fs::read_to_string(place::state().join("snapshot.tsv"))?)
        .ok_or_else(|| std::io::Error::other("控えが読めない"))?;
    let start = Instant::now();
    let changes = scan::diff(&old, &scan::scan(&place::watched())?);
    println!("{} 件の変化を {:.1}ms で見つけた", changes.len(), start.elapsed().as_secs_f64() * 1000.0);
    for change in changes.iter().take(20) {
        println!("{change:?}");
    }
    Ok(())
}

//! 大文字小文字だけの違いと、濁点の表し方（NFC / NFD）の違いを試す。

use std::fs;
use std::io;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use crate::{place, watch};

/// 「が」が1文字か、「か」＋濁点か
fn shown(name: &str) -> String {
    let form = if name.contains('\u{3099}') {
        "［濁点が別］"
    } else if name.contains('が') {
        "［1文字］"
    } else {
        ""
    };
    format!("{name}{form}")
}

fn list(dir: &Path) -> io::Result<String> {
    let mut names: Vec<String> = fs::read_dir(dir)?.map(|e| Ok(shown(&e?.file_name().to_string_lossy()))).collect::<io::Result<_>>()?;
    names.sort();
    Ok(names.join(" / "))
}

pub fn run() -> io::Result<()> {
    place::ready()?;
    let dir = place::watched().join("names");
    fs::create_dir_all(&dir)?;
    let (send, heard) = mpsc::channel();
    let _watcher = watch::start(&dir, move |event| {
        let _ = send.send(event);
    })
    .map_err(io::Error::other)?;
    let events = || {
        while let Ok(event) = heard.recv_timeout(Duration::from_millis(400)) {
            match event {
                Ok(e) => {
                    let paths: Vec<_> = e.paths.iter().map(|p| shown(&p.file_name().unwrap_or_default().to_string_lossy())).collect();
                    println!("    通知 {:?} {}", e.kind, paths.join(" "));
                }
                Err(_) => println!("    通知の失敗"),
            }
        }
    };
    events();
    let (one, two) = ("が.txt", "か\u{3099}.txt");
    type Step<'a> = (&'a str, Box<dyn Fn() -> io::Result<String> + 'a>);
    let steps: Vec<Step> = vec![
        ("memo.txt を作る", Box::new(|| fs::write(dir.join("memo.txt"), "1").map(|()| "できた".into()))),
        ("MEMO.txt という名前で読む", Box::new(|| fs::read_to_string(dir.join("MEMO.txt")))),
        ("MEMO.txt を「なければ作る」で作る", Box::new(|| fs::File::create_new(dir.join("MEMO.txt")).map(|_| "できた".into()))),
        (
            "memo.txt → Memo.txt に名前を変える",
            Box::new(|| fs::rename(dir.join("memo.txt"), dir.join("Memo.txt")).map(|()| "できた".into())),
        ),
        ("が［1文字］を作る", Box::new(|| fs::write(dir.join(one), "nfc").map(|()| "できた".into()))),
        ("か＋濁点の名前で読む", Box::new(|| fs::read_to_string(dir.join(two)))),
        ("か＋濁点の名前で上書きする", Box::new(|| fs::write(dir.join(two), "nfd").map(|()| "できた".into()))),
        ("が［1文字］→ か＋濁点 に名前を変える", Box::new(|| fs::rename(dir.join(one), dir.join(two)).map(|()| "できた".into()))),
        ("か＋濁点の名前で消す", Box::new(|| fs::remove_file(dir.join(two)).map(|()| "できた".into()))),
        ("か＋濁点の名前で新しく作る", Box::new(|| fs::write(dir.join(two), "nfd").map(|()| "できた".into()))),
        ("が［1文字］の名前で消す", Box::new(|| fs::remove_file(dir.join(one)).map(|()| "できた".into()))),
    ];
    for (title, step) in steps {
        match step() {
            Ok(said) => println!("{title} → {said}"),
            Err(e) => println!("{title} → 失敗 {:?}", e.kind()),
        }
        println!("    一覧 {}", list(&dir)?);
        events();
    }
    fs::remove_dir_all(&dir)
}

//! 見張りの試験。何かをして、通知に名前が出るまでの時間と、出なかったものを数える。

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use notify::{Event, RecommendedWatcher};

use crate::{place, scan, watch};

struct Ear {
    heard: Receiver<(Instant, notify::Result<Event>)>,
    _watcher: RecommendedWatcher,
}

#[derive(Default)]
struct Heard {
    /// 最初に名前が出た時刻
    seen: Vec<(PathBuf, Instant)>,
    kinds: Vec<String>,
    events: usize,
    /// 「取りこぼしたかもしれないので見直せ」の数
    rescans: usize,
    errors: usize,
}

impl Ear {
    fn new(root: &Path) -> io::Result<Ear> {
        let (send, heard) = mpsc::channel();
        let watcher = watch::start(root, move |event| {
            let _ = send.send((Instant::now(), event));
        })
        .map_err(io::Error::other)?;
        Ok(Ear { heard, _watcher: watcher })
    }

    /// 欲しい名前が全部出るまで待つ。出なければ `limit` まで
    fn wait(&self, want: &[PathBuf], limit: Duration) -> Heard {
        let mut all = Heard::default();
        let mut left: HashSet<&PathBuf> = want.iter().collect();
        let end = Instant::now() + limit;
        while !left.is_empty() {
            let Ok((at, event)) = self.heard.recv_timeout(end.saturating_duration_since(Instant::now())) else {
                break;
            };
            all.take(at, event, &mut left);
        }
        // 続いて来る分も受け取り、次の試験に混ざらないようにする
        while let Ok((at, event)) = self.heard.recv_timeout(Duration::from_millis(150)) {
            all.take(at, event, &mut left);
        }
        all
    }
}

impl Heard {
    fn take(&mut self, at: Instant, event: notify::Result<Event>, left: &mut HashSet<&PathBuf>) {
        match event {
            Ok(event) => {
                self.events += 1;
                self.rescans += usize::from(event.need_rescan());
                let kind = format!("{:?}", event.kind);
                if !self.kinds.contains(&kind) {
                    self.kinds.push(kind);
                }
                for path in event.paths {
                    if left.remove(&path) {
                        self.seen.push((path, at));
                    }
                }
            }
            Err(_) => self.errors += 1,
        }
    }
}

struct Case {
    title: &'static str,
    /// 前もって用意する
    before: fn(&Path, &Path) -> io::Result<()>,
    /// 測ること
    act: fn(&Path, &Path) -> io::Result<()>,
    /// 通知に出てほしい名前（見張る場所から見て）
    want: &'static [&'static str],
}

fn nothing(_: &Path, _: &Path) -> io::Result<()> {
    Ok(())
}

fn tree(at: &Path) -> io::Result<()> {
    fs::create_dir_all(at.join("sub"))?;
    fs::write(at.join("a"), "a")?;
    fs::write(at.join("sub/b"), "b")
}

const CASES: &[Case] = &[
    Case { title: "作る", before: nothing, act: |w, _| fs::write(w.join("f"), "1"), want: &["f"] },
    Case { title: "書き直す", before: |w, _| fs::write(w.join("f"), "1"), act: |w, _| fs::write(w.join("f"), "22"), want: &["f"] },
    Case {
        title: "名前を変える",
        before: |w, _| fs::write(w.join("f"), "1"),
        act: |w, _| fs::rename(w.join("f"), w.join("g")),
        want: &["f", "g"],
    },
    Case {
        title: "フォルダごと中で動かす（フォルダの名前）",
        before: |w, _| tree(&w.join("d")),
        act: |w, _| fs::rename(w.join("d"), w.join("e")),
        want: &["d", "e"],
    },
    Case {
        title: "フォルダごと中で動かす（中身の名前）",
        before: |w, _| tree(&w.join("d")),
        act: |w, _| fs::rename(w.join("d"), w.join("e")),
        want: &["e/a", "e/sub/b"],
    },
    Case {
        title: "フォルダごと外から入れる（フォルダの名前）",
        before: |_, o| tree(&o.join("d")),
        act: |w, o| fs::rename(o.join("d"), w.join("d")),
        want: &["d"],
    },
    Case {
        title: "フォルダごと外から入れる（中身の名前）",
        before: |_, o| tree(&o.join("d")),
        act: |w, o| fs::rename(o.join("d"), w.join("d")),
        want: &["d/a", "d/sub/b"],
    },
    Case {
        title: "フォルダごと外へ出す（フォルダの名前）",
        before: |w, _| tree(&w.join("d")),
        act: |w, o| fs::rename(w.join("d"), o.join("d")),
        want: &["d"],
    },
    Case { title: "消す", before: |w, _| fs::write(w.join("f"), "1"), act: |w, _| fs::remove_file(w.join("f")), want: &["f"] },
    Case {
        title: "フォルダごと消す（中身の名前も）",
        before: |w, _| tree(&w.join("d")),
        act: |w, _| fs::remove_dir_all(w.join("d")),
        want: &["d", "d/a", "d/sub", "d/sub/b"],
    },
    Case {
        title: "別名で書いて置き換える保存",
        before: |w, _| fs::write(w.join("f"), "1"),
        act: |w, _| {
            fs::write(w.join(".f.tmp"), "22")?;
            fs::rename(w.join(".f.tmp"), w.join("f"))
        },
        want: &["f"],
    },
    Case {
        title: "作ってすぐ消す",
        before: nothing,
        act: |w, _| {
            fs::write(w.join("f"), "1")?;
            fs::remove_file(w.join("f"))
        },
        want: &["f"],
    },
];

fn clean(dir: &Path) -> io::Result<()> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    fs::create_dir_all(dir)
}

pub fn run(times: usize) -> io::Result<()> {
    place::ready()?;
    let (inside, outside) = (place::watched().join("bench"), place::outside().join("bench"));
    println!("| すること | 回数 | 気づいた | 中央値 ms | 最大 ms | 通知の種類 |\n|---|---|---|---|---|---|");
    for case in CASES {
        let mut waits = Vec::new();
        let mut kinds: Vec<String> = Vec::new();
        for _ in 0..times {
            clean(&inside)?;
            clean(&outside)?;
            (case.before)(&inside, &outside)?;
            // 用意の分の通知が、見張りの始まりに混ざらないようにする
            std::thread::sleep(Duration::from_millis(60));
            let ear = Ear::new(&inside)?;
            ear.wait(&[], Duration::ZERO);
            let want: Vec<PathBuf> = case.want.iter().map(|n| inside.join(n)).collect();
            let start = Instant::now();
            (case.act)(&inside, &outside)?;
            let heard = ear.wait(&want, Duration::from_millis(500));
            if heard.seen.len() == want.len()
                && let Some(last) = heard.seen.iter().map(|(_, at)| *at).max()
            {
                waits.push(last.saturating_duration_since(start).as_secs_f64() * 1000.0);
            }
            for kind in heard.kinds {
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
        }
        waits.sort_by(f64::total_cmp);
        let ms = |v: Option<&f64>| v.map_or("—".into(), |v| format!("{v:.0}"));
        println!(
            "| {} | {times} | {} | {} | {} | {} |",
            case.title,
            waits.len(),
            ms(waits.get(waits.len() / 2)),
            ms(waits.last()),
            kinds.join("、")
        );
    }
    clean(&inside)?;
    fs::remove_dir(&inside)?;
    clean(&outside)?;
    fs::remove_dir(&outside)
}

/// 外から大量に入れる。`cp -R`（別のプロセス）で入れる
pub fn many(files: usize) -> io::Result<()> {
    place::ready()?;
    let (from, to) = (place::outside().join("many"), place::watched().join("many"));
    clean(&from)?;
    if to.exists() {
        fs::remove_dir_all(&to)?;
    }
    for i in 0..files {
        let dir = from.join(format!("{:03}", i / 100));
        if i % 100 == 0 {
            fs::create_dir(&dir)?;
        }
        fs::write(dir.join(format!("{i:05}.txt")), format!("{i}"))?;
    }
    let ear = Ear::new(&place::watched())?;
    ear.wait(&[], Duration::ZERO);
    let want: Vec<PathBuf> = scan::scan(&from)?.keys().map(|n| to.join(n)).collect();
    let start = Instant::now();
    Command::new("/bin/cp").arg("-R").args([&from, &to]).status()?;
    let copied = start.elapsed();
    let heard = ear.wait(&want, Duration::from_secs(10));
    let last = heard.seen.iter().map(|(_, at)| *at).max();
    println!(
        "{} 件を入れるのに {:.0}ms。名前が出た {} 件、出なかった {} 件。最後の1件は、始めてから {:.0}ms。通知 {}、見直せの合図 {}、失敗 {}",
        want.len(),
        copied.as_secs_f64() * 1000.0,
        heard.seen.len(),
        want.len() - heard.seen.len(),
        last.map_or(0.0, |t| (t - start).as_secs_f64() * 1000.0),
        heard.events,
        heard.rescans,
        heard.errors
    );
    let start = Instant::now();
    let found = scan::scan(&place::watched())?.len();
    println!("{found} 件を最初から見直すのに {:.0}ms", start.elapsed().as_secs_f64() * 1000.0);
    fs::remove_dir_all(&from)
}

/// 大きなファイルのコピー中。4MB ずつ、途中で少し休みながら書く
pub fn large(mb: usize) -> io::Result<()> {
    place::ready()?;
    let path = place::watched().join("large.bin");
    let ear = Ear::new(&place::watched())?;
    ear.wait(&[], Duration::ZERO);
    let start = Instant::now();
    let writing = {
        let path = path.clone();
        std::thread::spawn(move || -> io::Result<Instant> {
            let mut file = fs::File::create(path)?;
            let block = vec![7u8; 4 << 20];
            for _ in 0..mb / 4 {
                file.write_all(&block)?;
                std::thread::sleep(Duration::from_millis(15));
            }
            file.sync_all()?;
            drop(file);
            Ok(Instant::now())
        })
    };
    let mut told: Vec<(Instant, String, u64)> = Vec::new();
    while let Ok((at, event)) = ear.heard.recv_timeout(Duration::from_millis(if writing.is_finished() { 1000 } else { 60_000 })) {
        if let Ok(event) = event
            && event.paths.contains(&path)
        {
            told.push((at, format!("{:?}", event.kind), fs::metadata(&path).map_or(0, |m| m.len())));
        }
    }
    let end = writing.join().map_err(|_| io::Error::other("書く側が止まった"))??;
    println!("{mb}MB を {:.0}ms かけて書いた。通知は {} 回", (end - start).as_secs_f64() * 1000.0, told.len());
    for (at, kind, len) in &told {
        let after = if *at > end { "書き終えたあと" } else { "書いている間" };
        println!("  {:.0}ms {after} {kind} そのときの大きさ {}MB", (*at - start).as_secs_f64() * 1000.0, len >> 20);
    }
    fs::remove_file(path)
}

/// スリープをまたいで見張りが続くかを見る。5秒ごとにファイルを1つ作り、気づいたかを記録し続ける。
/// 時計が大きく飛んだところを、スリープとみなす
pub fn soak(seconds: u64) -> io::Result<()> {
    use std::time::SystemTime;
    place::ready()?;
    let dir = place::watched().join("soak");
    clean(&dir)?;
    let mut log = fs::File::create(place::state().join("soak.txt"))?;
    let ear = Ear::new(&dir)?;
    ear.wait(&[], Duration::ZERO);
    let begin = SystemTime::now();
    let (mut last, mut slept, mut heard, mut missed, mut after) = (begin, 0u32, 0u32, 0u32, 0u32);
    for i in 0.. {
        let now = SystemTime::now();
        if now.duration_since(begin).unwrap_or_default().as_secs() >= seconds {
            break;
        }
        let gap = now.duration_since(last).unwrap_or_default().as_secs();
        if gap > 20 {
            slept += 1;
            writeln!(log, "{gap} 秒あいた（スリープ）")?;
        }
        last = now;
        let path = dir.join(format!("{i:05}"));
        fs::write(&path, "1")?;
        if ear.wait(&[path], Duration::from_secs(2)).seen.len() == 1 {
            heard += 1;
            after += u32::from(slept > 0);
        } else {
            missed += 1;
        }
        writeln!(log, "スリープ {slept} 回。気づいた {heard}、気づかなかった {missed}（スリープのあとに気づいた {after}）")?;
        std::thread::sleep(Duration::from_secs(5));
    }
    Ok(())
}

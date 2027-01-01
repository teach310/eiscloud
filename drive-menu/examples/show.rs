//! 試験用。決まった場面をメニューバーに出す。道と名前は、作りもの。
//!
//! `cargo run -p eisdrive-menu --example show -- <場面> [--seconds N] [--open] [--churn N] [--folder 道]`
//! 場面：synced、sending、offline、deleted、deleted-there、changed、two、paused
//! `--open` はメニューを開く。`--churn` は、別のスレッドから、様子と質問を N 回替える。
//! 答えが届いたら、種類と番号だけを出す。

#![forbid(unsafe_code)]

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Mac だけで動く");
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    mac::main()
}

#[cfg(target_os = "macos")]
mod mac {
    use eisdrive::gate::{Question, Topic};
    use eisdrive::ports::Ask;
    use eisdrive_menu::mac::{App, Handle};
    use eisdrive_menu::{Reason, Status};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    const SCENES: [&str; 8] = ["synced", "sending", "offline", "deleted", "deleted-there", "changed", "two", "paused"];

    fn question(no: u64, topic: Topic, count: usize, folder: &str, name: &str, bytes: u64) -> Question {
        Question {
            no,
            topic,
            at: 0,
            ids: (0..count).map(|i| (format!("{no}-{i}"), None)).collect(),
            files: count - 1,
            bytes,
            examples: (1..=10).map(|i| format!("{folder}/{name} {i:03}.jpg")).collect(),
            folder: Some(folder.into()),
        }
    }

    fn scene(handle: &Handle, name: &str, turn: u64) {
        let deleted = question(turn * 2 + 1, Topic::DeletedHere, 12, "旅行", "写真", 48_300_000);
        let there = question(turn * 2 + 1, Topic::DeletedThere, 12, "旅行", "写真", 48_300_000);
        let changed = question(turn * 2 + 2, Topic::ChangedHere, 60, "記録", "メモ", 2_100_000);
        let (status, questions) = match name {
            "sending" => (Status::Sending { left: 1234 + turn }, vec![]),
            "offline" => (Status::Stopped(Reason::Offline), vec![]),
            "deleted" => (Status::Synced, vec![deleted]),
            "deleted-there" => (Status::Synced, vec![there]),
            "changed" => (Status::Synced, vec![changed]),
            "two" => (Status::Stopped(Reason::Offline), vec![deleted, changed]),
            // 質問が残っていても、止めている間は出ない
            "paused" => (Status::Paused, vec![deleted]),
            _ => (Status::Synced, vec![]),
        };
        handle.set_status(status);
        handle.show(&questions.iter().collect::<Vec<_>>());
    }

    pub fn main() -> Result<(), Box<dyn std::error::Error>> {
        let mut args = std::env::args().skip(1);
        let (mut name, mut seconds, mut open, mut churn, mut folder) = ("synced".to_string(), None, false, 0u64, None);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--seconds" => seconds = Some(args.next().ok_or("秒数がない")?.parse::<u64>()?),
                "--open" => open = true,
                "--churn" => churn = args.next().ok_or("回数がない")?.parse()?,
                "--folder" => folder = Some(PathBuf::from(args.next().ok_or("道がない")?)),
                _ if SCENES.contains(&arg.as_str()) => name = arg,
                _ => return Err(format!("場面は {}", SCENES.join("、")).into()),
            }
        }
        let folder = match folder {
            Some(folder) => folder,
            None => {
                let folder = std::env::temp_dir().join("eisdrive-menu-example");
                std::fs::create_dir_all(&folder)?;
                folder
            }
        };
        let app = App::new(folder)?;
        let handle = app.handle();
        let pressed = handle.clone();
        // 押したら、様子の行と項目が入れ替わる
        handle.on_pause(move |pause| pressed.set_status(if pause { Status::Paused } else { Status::Synced }));
        scene(&handle, &name, 0);
        std::thread::spawn(move || {
            let start = Instant::now();
            if open {
                std::thread::sleep(Duration::from_secs(1));
                handle.open_menu();
            }
            for turn in 1..=churn {
                scene(&handle, SCENES[turn as usize % SCENES.len()], turn);
                std::thread::sleep(Duration::from_millis(5));
            }
            if churn > 0 {
                println!("替えた回数: {churn}");
                scene(&handle, &name, 0);
            }
            loop {
                for (no, answer) in handle.answers() {
                    println!("答え: {answer:?} 番号 {no}");
                }
                if seconds.is_some_and(|s| start.elapsed() >= Duration::from_secs(s)) {
                    handle.quit();
                    // メニューが開いている間は、合図が届かない
                    std::thread::sleep(Duration::from_secs(1));
                    std::process::exit(0);
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
        app.run()
    }
}

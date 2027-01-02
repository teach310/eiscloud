//! 試験用。作りもののフォルダで、設定画面を開く。同期もサーバーも要らない。
//!
//! `cargo run -p eisdrive-menu --example settings -- <場面> [--seconds N] [--reopen]`
//! 場面：normal、thousand（1000件）、paused、offline（サーバーにつながらない）、nospace（オンにすると空きが足りない）
//! スイッチを押すと、少し待って、作りものの結果が返る。窓を閉じたあとは、メニューの「設定…」で開き直す。
//! `--reopen` は、閉じられたら数秒後に開き直す（開け閉めをくり返したときのメモリを測る）。
//! `-AppleInterfaceStyle Light` のような macOS の引数（`-` 1つと値）は、読み飛ばす。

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
    use eisdrive_menu::Status;
    use eisdrive_menu::mac::{App, Handle};
    use eisdrive_menu::settings::{Area, Closed, Folder, Group, Refused, Request, State};
    use std::collections::BTreeMap;
    use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
    use std::time::{Duration, Instant};

    const SCENES: [&str; 5] = ["normal", "thousand", "paused", "offline", "nospace"];
    /// 結果が返るまでと、外し終わるまで
    const ANSWER: Duration = Duration::from_millis(700);
    const REMOVED: Duration = Duration::from_secs(3);
    const REOPEN: Duration = Duration::from_secs(3);

    enum Event {
        /// 窓を開いた
        Opened,
        /// 窓を閉じた
        Closed,
        Pressed(Request),
    }

    fn folder(id: &str, parent: Option<&str>, name: &str, size: u64) -> Folder {
        Folder { id: id.into(), parent: parent.map(Into::into), name: name.into(), state: State::On, size }
    }

    fn fakes(scene: &str) -> Vec<(Group, Vec<Folder>)> {
        if scene == "thousand" {
            // いちばん上に 500 件。最初の1件を開くと、そのすぐ下に、あと 500 件
            let top = |i| folder(&format!("t{i}"), None, &format!("フォルダ {i:03}"), 1_000_000);
            let mut many = vec![top(0)];
            many.extend((0..500).map(|i| folder(&format!("u{i}"), Some("t0"), &format!("中のフォルダ {i:03}"), 2_000)));
            many.extend((1..500).map(top));
            return vec![(Group::Own, many), (Group::Family, vec![])];
        }
        let mut own = vec![
            folder("a", None, "写真", 12_400_000_000),
            folder("b", Some("a"), "旅行", 8_100_000_000),
            folder("c", Some("b"), "一日目", 3_000_000_000),
            folder("d", None, "書類", 2_000_000_000),
            folder("e", None, "動画", 8_100_000_000),
            folder("f", None, "改行と\n制御\u{7}の入った名前", 1_000),
            folder("g", None, &"とても長い名前のフォルダ".repeat(8), 0),
        ];
        own[1].state = State::Off;
        own[3].state = State::Removing;
        own[4].state = State::Off;
        let family = vec![folder("h", None, "アルバム", 5_500_000_000), folder("i", Some("h"), "古い写真", 900_000_000)];
        vec![(Group::Own, own), (Group::Family, family)]
    }

    /// 上がオフなら、`UpperOff` にして渡す。親は、必ず子より先にある（[`Area`]）
    fn listing(scene: &str, fakes: &[(Group, Vec<Folder>)]) -> Vec<Area> {
        let closed = match scene {
            "paused" => Some(Closed::Paused),
            "offline" => Some(Closed::NotReady),
            _ => None,
        };
        fakes
            .iter()
            .map(|(group, folders)| {
                let mut off = BTreeMap::new();
                let shown = folders
                    .iter()
                    .map(|f| {
                        let upper = f.parent.as_ref().is_some_and(|p| off.get(p) == Some(&true));
                        off.insert(f.id.clone(), upper || f.state != State::On);
                        let mut f = f.clone();
                        if upper {
                            f.state = State::UpperOff;
                        }
                        f
                    })
                    .collect();
                Area { group: *group, folders: closed.map_or(Ok(shown), Err) }
            })
            .collect()
    }

    fn set(fakes: &mut [(Group, Vec<Folder>)], request: &Request, state: State) {
        let found = fakes.iter_mut().filter(|(g, _)| *g == request.key.group).flat_map(|(_, f)| f).find(|f| f.id == request.key.id);
        if let Some(folder) = found {
            folder.state = state;
        }
    }

    /// 作りものの同期。画面が開いているかは、見ない（閉じていれば、画面の側が捨てる）
    fn pretend(handle: Handle, events: Receiver<Event>, scene: String, seconds: Option<u64>, reopen: bool) {
        let mut fakes = fakes(&scene);
        let start = Instant::now();
        let mut removing: Vec<(Instant, Request)> = Vec::new();
        let mut reopen_at = None;
        loop {
            match events.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::Opened) => handle.folders(listing(&scene, &fakes)),
                Ok(Event::Closed) => reopen_at = reopen.then(|| Instant::now() + REOPEN),
                Ok(Event::Pressed(request)) => {
                    std::thread::sleep(ANSWER);
                    let result = match scene.as_str() {
                        "nospace" if request.on => Err(Refused::NoSpace { need: 8_100_000_000, free: 3_000_000_000 }),
                        _ => Ok(()),
                    };
                    if result.is_ok() {
                        set(&mut fakes, &request, if request.on { State::On } else { State::Removing });
                        removing.retain(|(_, r)| r.key != request.key);
                        if !request.on {
                            removing.push((Instant::now() + REMOVED, request.clone()));
                        }
                    }
                    handle.switched(request.key, request.on, result);
                    handle.folders(listing(&scene, &fakes));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let now = Instant::now();
            if reopen_at.is_some_and(|at| at <= now) {
                reopen_at = None;
                handle.open_settings();
            }
            let (done, left): (Vec<_>, Vec<_>) = removing.into_iter().partition(|(at, _)| *at <= now);
            removing = left;
            for (_, request) in &done {
                set(&mut fakes, request, State::Off);
            }
            if !done.is_empty() {
                handle.folders(listing(&scene, &fakes));
            }
            if seconds.is_some_and(|s| start.elapsed() >= Duration::from_secs(s)) {
                handle.quit();
                std::thread::sleep(Duration::from_secs(1));
                std::process::exit(0);
            }
        }
    }

    pub fn main() -> Result<(), Box<dyn std::error::Error>> {
        let mut args = std::env::args().skip(1);
        let (mut scene, mut seconds, mut reopen) = ("normal".to_string(), None, false);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--seconds" => seconds = Some(args.next().ok_or("秒数がない")?.parse::<u64>()?),
                "--reopen" => reopen = true,
                _ if SCENES.contains(&arg.as_str()) => scene = arg,
                _ if arg.starts_with('-') && !arg.starts_with("--") => {
                    args.next();
                }
                _ => return Err(format!("場面は {}", SCENES.join("、")).into()),
            }
        }
        let folder = std::env::temp_dir().join("eisdrive-menu-example");
        std::fs::create_dir_all(&folder)?;
        let app = App::new(folder)?;
        let handle = app.handle();
        handle.set_status(if scene == "paused" { Status::Paused } else { Status::Synced });
        let (send, events) = channel();
        let opened = send.clone();
        handle.on_settings(move |shown| {
            let _ = opened.send(if shown { Event::Opened } else { Event::Closed });
        });
        handle.on_switch(move |request| {
            let _ = send.send(Event::Pressed(request));
        });
        handle.open_settings();
        std::thread::spawn(move || pretend(handle, events, scene, seconds, reopen));
        app.run()
    }
}
